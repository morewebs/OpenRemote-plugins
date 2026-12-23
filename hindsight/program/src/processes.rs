//! The programs this plugin starts: tools that end by themselves, and a server
//! that can outlive it and is found again by its id and the time it started.

use std::fs::File;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal, System};

const LOOK: Duration = Duration::from_millis(100);

/// An id alone can be another program's by now.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// In seconds since 1970.
    pub started: u64,
}

impl Process {
    pub fn of(child: &Child) -> Option<Self> {
        let pid = child.id();
        let system = look(ProcessesToUpdate::Some(&[Pid::from_u32(pid)]))?;
        let started = system.process(Pid::from_u32(pid))?.start_time();
        Some(Process { pid, started })
    }

    pub fn is_alive(&self) -> bool {
        let pid = Pid::from_u32(self.pid);
        look(ProcessesToUpdate::Some(&[pid])).is_some_and(|system| self.find(&system).is_some())
    }

    fn find<'a>(&self, system: &'a System) -> Option<&'a sysinfo::Process> {
        let process = system.process(Pid::from_u32(self.pid))?;
        // Linux works the time out from the clock, so it can be a second off.
        let same = process.start_time().abs_diff(self.started) <= 2;
        (same && process.status() != ProcessStatus::Zombie).then_some(process)
    }

    /// Asks it to end, where a system can ask; after `wait` it is made to, with
    /// everything it started. True once it is gone.
    pub fn end(&self, wait: Duration) -> bool {
        let pid = Pid::from_u32(self.pid);
        let asked = look(ProcessesToUpdate::Some(&[pid])).and_then(|system| {
            let process = self.find(&system)?;
            process.kill_with(Signal::Term)
        });
        if asked == Some(true) && self.gone_within(wait) {
            return true;
        }
        self.kill();
        self.gone_within(Duration::from_secs(2))
    }

    /// Kills it and what it started, but not what outlived the program between
    /// them: Postgres is stopped by its own tool.
    pub fn kill(&self) {
        let Some(system) = look(ProcessesToUpdate::All) else {
            return;
        };
        let Some(first) = self.find(&system) else {
            return;
        };
        let mut tree = vec![first];
        let mut next = 0;
        while next < tree.len() {
            let parent = tree[next];
            for process in system.processes().values() {
                // A dead parent's id can be in use again: a child is never older.
                if process.parent() == Some(parent.pid())
                    && process.start_time() + 2 >= parent.start_time()
                    && !tree.iter().any(|known| known.pid() == process.pid())
                {
                    tree.push(process);
                }
            }
            next += 1;
        }
        for process in tree {
            process.kill();
        }
    }

    fn gone_within(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        while self.is_alive() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(LOOK);
        }
        true
    }
}

fn look(which: ProcessesToUpdate) -> Option<System> {
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(which, true, ProcessRefreshKind::nothing());
    Some(system)
}

/// Runs a tool to its end. What it says goes to the file `said`: a pipe would
/// stay open for as long as anything the tool leaves running. An error ends
/// with its last line.
pub fn run(
    command: &mut Command,
    said: &Path,
    limit: Duration,
    go_on: &dyn Fn() -> bool,
) -> Result<(), String> {
    let name = Path::new(command.get_program()).file_stem();
    let name = name.unwrap_or_default().to_string_lossy().into_owned();
    let failed = |e: std::io::Error| format!("{name} could not run: {e}");
    let out = File::create(said).map_err(failed)?;
    command
        .stdin(Stdio::null())
        .stdout(out.try_clone().map_err(failed)?)
        .stderr(out);
    quiet(command);
    let mut child = command.spawn().map_err(failed)?;
    let until = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("{name} failed: {}", last_words(said)))
            };
        }
        let why = if !go_on() {
            "cancelled".to_string()
        } else if Instant::now() > until {
            format!("{name} did not finish")
        } else {
            std::thread::sleep(LOOK);
            continue;
        };
        if let Some(process) = Process::of(&child) {
            process.kill();
        }
        let _ = child.kill();
        let _ = child.wait();
        return Err(why);
    }
}

/// The end of a log, short enough to show.
pub fn last_words(log: &Path) -> String {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = lines.next_back().unwrap_or("it did not say why");
    line.chars().take(200).collect()
}

/// No console window for each program on Windows.
pub fn quiet(command: &mut Command) {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, windows::CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = command;
}

/// Starts a program that does not end with this one. `outlive` also takes it
/// out of the group RMA ends its programs with on Windows; the answer says
/// whether that was allowed.
pub fn start_apart(command: &mut Command, outlive: bool) -> std::io::Result<(Child, bool)> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let flags = windows::CREATE_NO_WINDOW | windows::CREATE_NEW_PROCESS_GROUP;
        if outlive {
            command.creation_flags(flags | windows::CREATE_BREAKAWAY_FROM_JOB);
            if let Ok(child) = command.spawn() {
                return Ok((child, true));
            }
        }
        command.creation_flags(flags);
        Ok((command.spawn()?, !outlive))
    }
    #[cfg(unix)]
    {
        let _ = outlive;
        std::os::unix::process::CommandExt::process_group(command, 0);
        Ok((command.spawn()?, true))
    }
}

/// Keeps our pipes to RMA out of what we start. Windows hands a child every
/// inheritable handle, and RMA waits for the pipes to close to see us go.
pub fn keep_pipes_private() {
    #[cfg(windows)]
    windows::keep_std_handles();
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    pub const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const HANDLE_FLAG_INHERIT: u32 = 1;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }

    pub fn keep_std_handles() {
        use std::os::windows::io::AsRawHandle;
        let handles = [
            std::io::stdin().as_raw_handle(),
            std::io::stdout().as_raw_handle(),
            std::io::stderr().as_raw_handle(),
        ];
        for handle in handles.into_iter().filter(|h| !h.is_null()) {
            // SAFETY: the handle is this process's own and stays open; only its
            // inherit flag changes.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleeper() -> Child {
        let mut command = if cfg!(windows) {
            let mut ping = Command::new("ping");
            ping.args(["-n", "60", "127.0.0.1"]);
            ping
        } else {
            let mut sleep = Command::new("sleep");
            sleep.arg("60");
            sleep
        };
        command.stdout(Stdio::null());
        start_apart(&mut command, false).unwrap().0
    }

    #[test]
    fn a_process_is_known_by_its_id_and_its_start() {
        let mut child = sleeper();
        let process = Process::of(&child).unwrap();
        assert!(process.is_alive());
        let other = Process {
            started: process.started - 100,
            ..process
        };
        assert!(!other.is_alive());
        // Another program with that id is left alone.
        other.kill();
        assert!(child.try_wait().unwrap().is_none());
        assert!(process.end(Duration::from_secs(5)));
        child.wait().unwrap();
    }

    #[test]
    fn a_tool_that_is_cancelled_or_fails_says_so() {
        let said = std::env::temp_dir().join(format!("hsp-{}.log", std::process::id()));
        let mut slow = Command::new(if cfg!(windows) { "ping" } else { "sleep" });
        slow.args(if cfg!(windows) {
            &["-n", "60", "127.0.0.1"][..]
        } else {
            &["60"][..]
        });
        let began = Instant::now();
        let why = run(&mut slow, &said, Duration::from_secs(60), &|| false);
        assert_eq!(why.unwrap_err(), "cancelled");
        assert!(began.elapsed() < Duration::from_secs(10));

        let mut git = Command::new("git");
        git.arg("no-such-command");
        let why = run(&mut git, &said, Duration::from_secs(20), &|| true).unwrap_err();
        assert!(why.starts_with("git failed: "), "{why}");
        std::fs::remove_file(said).unwrap();
    }
}
