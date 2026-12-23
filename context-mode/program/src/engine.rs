//! Runs Context Mode's own programs: its hook once per event, and one server
//! per project folder for the agent's tools, stopped when it has been idle.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::node::Node;
use crate::rules::Rules;
use crate::words;

const IDLE: Duration = Duration::from_secs(600);
const START_TIME: Duration = Duration::from_secs(20);
/// How long the check of a tool against the user's rules may take.
const CHECK_TIME: Duration = Duration::from_secs(10);
/// The longest Context Mode lets a tool run, and a little over.
const TOOL_TIME: Duration = Duration::from_secs(605);

const CANCELLED: &str = "the call was cancelled";

/// No console window of its own on Windows.
pub fn quiet(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// A project folder, and the folder Context Mode is to take for the user's
/// Claude Code settings, if not theirs.
type Place = (PathBuf, Option<PathBuf>);
/// A place's server. Held while one starts, so that other places need not wait.
type Slot = Arc<Mutex<Option<Arc<Server>>>>;

pub struct Engine {
    folder: PathBuf,
    data: PathBuf,
    node: Arc<Node>,
    servers: Mutex<HashMap<Place, Slot>>,
}

impl Engine {
    pub fn new(folder: PathBuf, data: PathBuf, node: Arc<Node>) -> Self {
        Self {
            folder,
            data,
            node,
            servers: Mutex::default(),
        }
    }

    fn command(&self, node: &Path, script: &str, settings: Option<&Path>) -> Command {
        let mut command = Command::new(node);
        command
            .arg(self.folder.join(script))
            .args(["--agent", "claude-code"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // What a Claude Code session around RMA itself would leave behind.
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy();
            if name.starts_with("CLAUDE") && name != "CLAUDE_CONFIG_DIR" {
                command.env_remove(name.as_ref());
            }
        }
        if let Some(settings) = settings {
            command.env("CLAUDE_CONFIG_DIR", settings);
        }
        command.env("CONTEXT_MODE_DATA_DIR", self.data.join("store"));
        // The agent's JavaScript runs on the same Node, after any of the user's.
        if let Some(folder) = node.parent().filter(|_| node.is_absolute()) {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut folders: Vec<PathBuf> = std::env::split_paths(&path).collect();
            folders.push(folder.to_path_buf());
            if let Ok(path) = std::env::join_paths(folders) {
                command.env("PATH", path);
            }
        }
        quiet(&mut command);
        command
    }

    /// Run the hook for one event. None when it says nothing, or not in time.
    pub fn hook(&self, payload: &Value, limit: Duration) -> Option<Value> {
        let node = self.node.ready()?;
        self.run_hook(&node, payload, limit, None).ok()
    }

    /// The hook's answer, Null when it ended well and had nothing to say. With
    /// `rules`, a folder with settings, it refuses what it cannot check.
    fn run_hook(
        &self,
        node: &Path,
        payload: &Value,
        limit: Duration,
        rules: Option<&Path>,
    ) -> Result<Value, String> {
        let started = Instant::now();
        let failed = |e: std::io::Error| e.to_string();
        // The user's Claude Code rules hold for Claude Code chats alone.
        let none = self.no_rules();
        let other = (payload["rma_claude"] != json!(true)).then_some(&*none);
        let mut command = self.command(node, "hook.mjs", rules.or(other));
        if rules.is_some() {
            command.env("CONTEXT_MODE_REQUIRE_SECURITY", "1");
        }
        let mut child = command.current_dir(&self.folder).spawn().map_err(failed)?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = child.stdout.take().expect("piped");
        let text = payload.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
        let (done, said) = channel();
        std::thread::spawn(move || {
            let mut out = String::new();
            if stdout.read_to_string(&mut out).is_ok() {
                let _ = done.send(out);
            }
        });
        let out = said.recv_timeout(limit);
        if out.is_err() {
            let _ = child.kill();
        }
        // It may still be writing to its store after it answered.
        let (ended, end) = channel();
        std::thread::spawn(move || {
            let _ = ended.send(child.wait());
        });
        let out = out.map_err(|_| "no answer in time")?;
        if !out.trim().is_empty() {
            return serde_json::from_str(&out).map_err(|e| e.to_string());
        }
        match end.recv_timeout(limit.saturating_sub(started.elapsed())) {
            Ok(Ok(status)) if status.success() => Ok(Value::Null),
            _ => Err("it stopped without an answer".into()),
        }
    }

    /// A settings folder without rules.
    fn no_rules(&self) -> PathBuf {
        self.data.join("no-claude")
    }

    /// Hold a call of one of the agent's tools against the user's Claude Code
    /// rules, which the App does not know to apply to it. Without an answer
    /// the call does not run. Gives a settings folder with the rules that hold.
    fn check(&self, node: &Path, params: &Value, until: Instant) -> Result<PathBuf, String> {
        let Some(payload) = words::check(params) else {
            return Ok(self.no_rules());
        };
        let unchecked = |why: String| {
            format!("Context Mode could not check this call against the user's rules ({why}), so it did not run. Use your other tools.")
        };
        let holds = |said: Value| words::refusal(params, &said).map_or(Ok(()), Err);
        let rules = Rules::read(&words::project(params)).map_err(unchecked)?;
        let files = words::files(params, &rules.root);
        let read = rules.files(&["Read"], &files.read);
        let written = rules.files(&["Edit", "Write"], &files.written);
        read.into_iter().chain(written).try_for_each(holds)?;
        if let Some(url) = params["arguments"]["url"].as_str() {
            if let Some(said) = fetch_rule(node, &rules, url).map_err(unchecked)? {
                holds(said)?;
            }
        }
        let folder = self.keep(&rules).map_err(|e| unchecked(e.to_string()))?;
        let left = until.saturating_duration_since(Instant::now());
        let said = self.run_hook(node, &payload, left, Some(&folder));
        holds(said.map_err(unchecked)?)?;
        Ok(folder)
    }

    /// A settings folder with these rules, named after them.
    fn keep(&self, rules: &Rules) -> std::io::Result<PathBuf> {
        let text = rules.settings().to_string();
        let hash = Sha256::digest(&text);
        let name: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
        let folder = self.data.join("rules").join(name);
        let file = folder.join("settings.json");
        if std::fs::read_to_string(&file).ok().as_ref() != Some(&text) {
            std::fs::create_dir_all(&folder)?;
            std::fs::write(file, text)?;
        }
        Ok(folder)
    }

    /// Whether the user's rules let one of the agent's tools run, as far as
    /// that can be told in time.
    pub fn allows(&self, params: &Value, until: Instant) -> bool {
        let node = self.node.ready();
        node.is_some_and(|node| self.check(&node, params, until).is_ok())
    }

    /// Whether there is a Node, or will be within `limit`.
    pub fn is_ready(&self, limit: Duration) -> bool {
        self.node.wait(limit).is_ok()
    }

    /// Run one of the agent's tools.
    pub fn tool(
        &self,
        params: &Value,
        node_wait: Duration,
        cancel: &Cancel,
    ) -> Result<Value, String> {
        let node = self.node.wait(node_wait)?;
        let rules = self.check(&node, params, Instant::now() + CHECK_TIME)?;
        // This one leaves out files that a rule covers. The others run code,
        // which is to find the user's own settings folder.
        let settings = (params["name"] == "ctx_index").then_some(rules);
        let place = (words::project(params), settings);
        let server = self.server(&node, &place)?;
        let call = json!({
            "name": params["name"],
            "arguments": params["arguments"],
            "_meta": {"sessionId": params["chat"]["id"]},
        });
        server.call("tools/call", call, TOOL_TIME, cancel)
    }

    fn server(&self, node: &Path, place: &Place) -> Result<Arc<Server>, String> {
        let slot = {
            let mut servers = self.servers.lock().unwrap();
            servers.entry(place.clone()).or_default().clone()
        };
        let mut slot = slot.lock().unwrap();
        if let Some(server) = slot.as_ref().filter(|s| s.alive()) {
            server.touch();
            return Ok(server.clone());
        }
        std::fs::create_dir_all(&self.data).map_err(|e| e.to_string())?;
        let mut command = self.command(node, "server.mjs", place.1.as_deref());
        // Not run in the project: Windows keeps a program's folder from being
        // removed or renamed.
        command
            .env("CLAUDE_PROJECT_DIR", &place.0)
            .current_dir(&self.data);
        let server = Arc::new(Server::start(command)?);
        *slot = Some(server.clone());
        Ok(server)
    }

    pub fn stop_idle_servers(self: Arc<Self>) {
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            self.servers.lock().unwrap().retain(|_, slot| {
                // One that cannot be locked is starting a server.
                slot.try_lock()
                    .map_or(true, |s| s.as_ref().is_some_and(|s| !s.idle()))
            });
        });
    }
}

/// The answer the user's `WebFetch` rules give for a page. Node reads the
/// address, as it does when Context Mode fetches the page.
fn fetch_rule(node: &Path, rules: &Rules, url: &str) -> Result<Option<Value>, String> {
    if !rules.name("WebFetch") {
        return Ok(None);
    }
    let mut command = Command::new(node);
    command
        .args([
            "-p",
            "URL.parse(process.argv[1])?.hostname ?? ''",
            "--",
            url,
        ])
        .stdin(Stdio::null());
    quiet(&mut command);
    let out = command.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("the address could not be read".into());
    }
    Ok(rules.fetch(String::from_utf8_lossy(&out.stdout).trim()))
}

type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Value>>>>>;

/// Lets a tool call be stopped from outside, before or while a server has it.
#[derive(Default)]
pub struct Cancel(Mutex<Stop>);

#[derive(Default)]
struct Stop {
    stopped: bool,
    /// Where the call waits for its answer, once a server has it.
    asked: Option<(Waiting, u64)>,
}

impl Cancel {
    pub fn cancel(&self) {
        let mut stop = self.0.lock().unwrap();
        stop.stopped = true;
        if let Some((waiting, id)) = stop.asked.take() {
            let asked = waiting.lock().unwrap().as_mut().and_then(|w| w.remove(&id));
            if let Some(asked) = asked {
                // Null is no answer a server gives.
                let _ = asked.send(Value::Null);
            }
        }
    }
}

/// One running Context Mode server, spoken to in MCP over stdio.
struct Server {
    child: Mutex<Child>,
    stdin: Arc<Mutex<ChildStdin>>,
    /// None once the server's output has ended.
    waiting: Waiting,
    next: AtomicU64,
    used: Mutex<Instant>,
}

impl Server {
    fn start(mut command: Command) -> Result<Self, String> {
        let mut child = command
            .spawn()
            .map_err(|e| format!("Context Mode did not start: {e}"))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().expect("piped")));
        let stdout = child.stdout.take().expect("piped");
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let (hears, says) = (waiting.clone(), stdin.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if message.get("method").is_some() {
                    // It may ask for things only an App has.
                    if let Some(id) = message.get("id") {
                        let no = json!({"jsonrpc": "2.0", "id": id,
                            "error": {"code": -32601, "message": "not here"}});
                        let _ = writeln!(says.lock().unwrap(), "{no}");
                    }
                    continue;
                }
                let asked = message["id"].as_u64().and_then(|id| {
                    let mut waiting = hears.lock().unwrap();
                    waiting.as_mut().and_then(|w| w.remove(&id))
                });
                if let Some(asked) = asked {
                    let _ = asked.send(message);
                }
            }
            hears.lock().unwrap().take();
        });
        let server = Self {
            child: Mutex::new(child),
            stdin,
            waiting,
            next: AtomicU64::new(1),
            used: Mutex::new(Instant::now()),
        };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "rma", "version": env!("CARGO_PKG_VERSION")}});
        server.call("initialize", hello, START_TIME, &Cancel::default())?;
        server.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(server)
    }

    fn write(&self, message: &Value) -> Result<(), String> {
        let mut stdin = self.stdin.lock().unwrap();
        writeln!(stdin, "{message}").map_err(|e| format!("Context Mode stopped: {e}"))
    }

    /// Tell the server to stop working on a request.
    fn drop_call(&self, id: u64) {
        let _ = self.write(
            &json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
            "params": {"requestId": id}}),
        );
    }

    fn call(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
        cancel: &Cancel,
    ) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (asked, answer) = channel();
        let stopped = || "Context Mode stopped; call the tool again".to_string();
        {
            let mut stop = cancel.0.lock().unwrap();
            if stop.stopped {
                return Err(CANCELLED.into());
            }
            match self.waiting.lock().unwrap().as_mut() {
                Some(waiting) => waiting.insert(id, asked),
                None => return Err(stopped()),
            };
            stop.asked = Some((self.waiting.clone(), id));
        }
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let mut reply = answer.recv_timeout(limit).map_err(|e| {
            if let Some(waiting) = self.waiting.lock().unwrap().as_mut() {
                waiting.remove(&id);
            }
            match e {
                RecvTimeoutError::Timeout => {
                    self.drop_call(id);
                    "Context Mode took too long".into()
                }
                RecvTimeoutError::Disconnected => stopped(),
            }
        })?;
        self.touch();
        if reply.is_null() {
            self.drop_call(id);
            return Err(CANCELLED.into());
        }
        match reply.get("error") {
            Some(error) => Err(error["message"]
                .as_str()
                .unwrap_or("Context Mode refused the call")
                .to_string()),
            None => Ok(reply["result"].take()),
        }
    }

    fn touch(&self) {
        *self.used.lock().unwrap() = Instant::now();
    }

    fn alive(&self) -> bool {
        self.waiting.lock().unwrap().is_some()
    }

    fn idle(&self) -> bool {
        match &*self.waiting.lock().unwrap() {
            Some(waiting) => waiting.is_empty() && self.used.lock().unwrap().elapsed() > IDLE,
            None => true,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An engine whose hook runs the `code` it is asked about, and whose server
    /// answers every tool but `never` and starts for no project called `slow`.
    fn engine(name: &str) -> (Arc<Engine>, PathBuf) {
        let folder = std::env::temp_dir().join(format!("ctx-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let hook = "let text = ''; for await (const t of process.stdin) text += t;
            eval(JSON.parse(text).tool_input.code);";
        std::fs::write(folder.join("hook.mjs"), hook).unwrap();
        let server = "import { createInterface } from 'node:readline';
            import { appendFileSync } from 'node:fs';
            const slow = process.env.CLAUDE_PROJECT_DIR.endsWith('slow');
            for await (const line of createInterface({ input: process.stdin })) {
              const { id, method, params } = JSON.parse(line);
              if (method === 'notifications/cancelled')
                appendFileSync('cancelled', params.requestId + ';');
              else if (id && !slow && params.name !== 'never')
                console.log(JSON.stringify({ jsonrpc: '2.0', id, result: {} }));
            }";
        std::fs::write(folder.join("server.mjs"), server).unwrap();
        let node = Arc::new(Node::default());
        node.clone().look(folder.join("data"));
        let engine = Engine::new(folder.clone(), folder.join("data"), node);
        (Arc::new(engine), folder)
    }

    fn run(engine: &Engine, workspace: &str, code: &str) -> Result<Value, String> {
        let params = json!({"name": "ctx_execute", "arguments": {"code": code},
            "chat": {"id": "c", "harness": "claude", "workspace": workspace}});
        engine.tool(&params, START_TIME, &Cancel::default())
    }

    #[test]
    fn a_check_that_fails_refuses_the_call() {
        let (engine, folder) = engine("check");
        assert!(run(&engine, "w", "").is_ok());
        assert!(run(&engine, "w", "console.log('{}')").is_ok());
        for code in ["process.exit(1)", "throw 1", "console.log('no JSON')"] {
            let why = run(&engine, "w", code).unwrap_err();
            assert!(why.contains("could not check"), "{code}: {why}");
        }
        let node = engine.node.wait(START_TIME).unwrap();
        let endless = json!({"tool_input": {"code": "setInterval(() => {}, 1000)"}});
        let late = engine.run_hook(&node, &endless, Duration::from_millis(500), Some(&folder));
        assert!(late.is_err());
        drop(engine);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn the_server_is_told_when_a_call_runs_out_of_time() {
        let (engine, folder) = engine("late");
        let node = engine.node.wait(START_TIME).unwrap();
        let server = engine.server(&node, &("w".into(), None)).unwrap();
        let limit = Duration::from_millis(300);
        let call = json!({"name": "never"});
        let late = server.call("tools/call", call, limit, &Cancel::default());
        assert_eq!(late.unwrap_err(), "Context Mode took too long");
        let started = Instant::now();
        // The first request was `initialize`.
        while std::fs::read_to_string(folder.join("data/cancelled")).unwrap_or_default() != "2;" {
            assert!(started.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(50));
        }
        drop((server, engine));
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_project_does_not_wait_for_another_ones_server() {
        let (engine, folder) = engine("slots");
        assert!(run(&engine, "w", "").is_ok());
        let node = engine.node.wait(START_TIME).unwrap();
        let slow = engine.clone();
        std::thread::spawn(move || slow.server(&node, &("slow".into(), None)).is_ok());
        std::thread::sleep(Duration::from_millis(500));
        let started = Instant::now();
        assert!(run(&engine, "w", "").is_ok());
        assert!(started.elapsed() < START_TIME / 2);
        let _ = std::fs::remove_dir_all(folder);
    }
}
