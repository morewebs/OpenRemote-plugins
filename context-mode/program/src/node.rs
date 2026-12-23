//! The Node that runs Context Mode: the computer's own when it is new enough,
//! else one fetched from nodejs.org into the plugin's data folder, checked
//! against the hash below.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// The oldest Node Context Mode runs on.
const OLDEST: [u32; 3] = [24, 15, 0];
const VERSION: &str = "v24.22.1";
/// After a fetch that failed, the next one waits this long.
const RETRY: Duration = Duration::from_secs(600);

/// The file on nodejs.org for this system and its SHA-256, from the release's
/// SHASUMS256.txt.
fn release() -> Option<(&'static str, &'static str)> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => (
            "win-x64/node.exe",
            "d702daa815eabbff763c7d3808e235cf031cf2ca70211b56847bc72f51e240e5",
        ),
        ("windows", "aarch64") => (
            "win-arm64/node.exe",
            "8bea91dc437fe01e7d92ef0efc6c9eaf654369aaba9b2d3e9841552ea7b95a00",
        ),
        ("macos", "aarch64") => (
            "node-v24.22.1-darwin-arm64.tar.gz",
            "89c682593d76cd44233fa53b1563264e7de9cbb189cad169135c5b4fadfbc0a7",
        ),
        ("macos", "x86_64") => (
            "node-v24.22.1-darwin-x64.tar.gz",
            "d132557e7ee2b85af08b0c8c34338e65c6430f2238d01f727728ef42dc83b035",
        ),
        ("linux", "aarch64") => (
            "node-v24.22.1-linux-arm64.tar.gz",
            "33c37be234ba8bee041961047b19160f4d7d0f164e8e246f78bdd10feff148b3",
        ),
        ("linux", "x86_64") => (
            "node-v24.22.1-linux-x64.tar.gz",
            "eb6728e77c576a35162c122c45ccadf224d89ff00abc8dae46cc2897c6002d7c",
        ),
        _ => return None,
    })
}

#[derive(Default)]
enum State {
    #[default]
    Unasked,
    Looking,
    Ready(PathBuf),
    Failed(String, Instant),
}

#[derive(Default)]
pub struct Node {
    state: Mutex<State>,
    changed: Condvar,
    data: Mutex<PathBuf>,
}

impl Node {
    /// Find or fetch Node on a thread of its own.
    pub fn look(self: Arc<Self>, data: PathBuf) {
        *self.data.lock().unwrap() = data.clone();
        *self.state.lock().unwrap() = State::Looking;
        std::thread::spawn(move || {
            let found = find(&data).map_or_else(|| fetch(&data), Ok);
            *self.state.lock().unwrap() = match found {
                Ok(path) => State::Ready(path),
                Err(why) => {
                    eprintln!("no Node to run Context Mode with: {why}");
                    State::Failed(why, Instant::now())
                }
            };
            self.changed.notify_all();
        });
    }

    /// Node if it is there now. A failed fetch is tried again after a while.
    pub fn ready(self: &Arc<Self>) -> Option<PathBuf> {
        let again = match &*self.state.lock().unwrap() {
            State::Ready(path) => return Some(path.clone()),
            State::Failed(_, at) => at.elapsed() > RETRY,
            _ => false,
        };
        if again {
            let data = self.data.lock().unwrap().clone();
            self.clone().look(data);
        }
        None
    }

    /// Node, waiting for one that is on its way.
    pub fn wait(self: &Arc<Self>, limit: Duration) -> Result<PathBuf, String> {
        self.ready();
        let state = self.state.lock().unwrap();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, limit, |s| matches!(s, State::Looking))
            .unwrap();
        match &*state {
            State::Ready(path) => Ok(path.clone()),
            State::Failed(why, _) => Err(format!(
                "Context Mode cannot run: {why}. Use your other tools."
            )),
            _ => Err(
                "Context Mode is still getting ready. Use your other tools for now.".to_string(),
            ),
        }
    }
}

/// The program's name inside the plugin's data folder.
fn kept(data: &Path) -> PathBuf {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    data.join(format!("node-{VERSION}")).join(name)
}

fn find(data: &Path) -> Option<PathBuf> {
    // An app started from the desktop may not have the shell's PATH.
    let places = [
        PathBuf::from("node"),
        kept(data),
        PathBuf::from("/opt/homebrew/bin/node"),
        PathBuf::from("/usr/local/bin/node"),
    ];
    places.into_iter().find(|p| new_enough(p))
}

fn new_enough(node: &Path) -> bool {
    let mut command = Command::new(node);
    command.arg("--version").stdin(Stdio::null());
    crate::engine::quiet(&mut command);
    command
        .output()
        .is_ok_and(|o| o.status.success() && is_new(&String::from_utf8_lossy(&o.stdout)))
}

fn is_new(version: &str) -> bool {
    let parts: Vec<u32> = version
        .trim()
        .trim_start_matches('v')
        .split('.')
        .map_while(|p| p.parse().ok())
        .collect();
    parts.len() == 3 && parts[..] >= OLDEST[..]
}

fn fetch(data: &Path) -> Result<PathBuf, String> {
    let (file, hash) = release().ok_or("this system has no Node build it can use")?;
    let url = format!("https://nodejs.org/dist/{VERSION}/{file}");
    let config = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(900)))
        .build();
    let failed = |e: &dyn std::fmt::Display| format!("Node could not be fetched ({e})");
    let mut response = ureq::Agent::new_with_config(config)
        .get(&url)
        .call()
        .map_err(|e| failed(&e))?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| failed(&e))?;
    put(data, &bytes, file, hash).map_err(|e| failed(&e))
}

/// Keep a fetched Node only when it is the one the hash names.
fn put(data: &Path, bytes: &[u8], file: &str, hash: &str) -> Result<PathBuf, String> {
    let got: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != hash {
        return Err("what arrived is not the release it should be".into());
    }
    let program = kept(data);
    let folder = program.parent().expect("a folder of its own");
    let text = |e: std::io::Error| e.to_string();
    std::fs::create_dir_all(folder).map_err(text)?;
    // Written beside its place, so a half-written one is never run.
    let part = folder.join("part");
    std::fs::write(&part, bytes).map_err(text)?;
    if file.ends_with(".tar.gz") {
        let name = file.trim_end_matches(".tar.gz");
        let status = Command::new("tar")
            .args(["-xzf", "part", "--strip-components=2"])
            .arg(format!("{name}/bin/node"))
            .current_dir(folder)
            .status()
            .map_err(text)?;
        let _ = std::fs::remove_file(&part);
        if !status.success() {
            return Err("its archive did not open".into());
        }
    } else {
        std::fs::rename(&part, &program).map_err(text)?;
    }
    if new_enough(&program) {
        Ok(program)
    } else {
        Err("it does not run on this system".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_node_context_mode_runs_on_will_do() {
        assert!(is_new("v24.15.0\n"));
        assert!(is_new("v26.0.1"));
        assert!(!is_new("v24.14.9"));
        assert!(!is_new("v22.20.0"));
        assert!(!is_new("not node"));
    }

    #[test]
    fn a_download_that_is_not_the_release_is_never_kept() {
        let data = std::env::temp_dir().join(format!("ctx-node-{}", std::process::id()));
        assert!(put(&data, b"something else", "win-x64/node.exe", "00").is_err());
        assert!(!data.exists());
    }
}
