//! Runs Context Mode's own programs: its hook once per event, and one server
//! per project folder for the agent's tools, stopped when it has been idle.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::node::Node;
use crate::words;

const IDLE: Duration = Duration::from_secs(600);
const START_TIME: Duration = Duration::from_secs(20);
/// The longest Context Mode lets a tool run, and a little over.
const TOOL_TIME: Duration = Duration::from_secs(605);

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

/// A project folder, and whether its chat is Claude Code's.
type Place = (PathBuf, bool);

pub struct Engine {
    folder: PathBuf,
    data: PathBuf,
    node: Arc<Node>,
    servers: Mutex<HashMap<Place, Arc<Server>>>,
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

    fn command(&self, node: &Path, script: &str, claude: bool) -> Command {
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
        // The user's Claude Code rules hold for Claude Code chats alone.
        if !claude {
            command.env("CLAUDE_CONFIG_DIR", self.data.join("no-claude"));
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
        let claude = payload["rma_claude"] == json!(true);
        let mut child = self
            .command(&node, "hook.mjs", claude)
            .current_dir(&self.folder)
            .spawn()
            .ok()?;
        let mut stdin = child.stdin.take()?;
        let mut stdout = child.stdout.take()?;
        let text = payload.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
        let (done, said) = channel();
        std::thread::spawn(move || {
            let mut out = String::new();
            let _ = stdout.read_to_string(&mut out);
            let _ = done.send(out);
        });
        let out = said.recv_timeout(limit);
        if out.is_err() {
            let _ = child.kill();
        }
        // It may still be writing to its store after it answered.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        serde_json::from_str(&out.ok()?).ok()
    }

    /// Run one of the agent's tools.
    pub fn tool(&self, params: &Value, node_wait: Duration) -> Result<Value, String> {
        let node = self.node.wait(node_wait)?;
        let place = (words::project(params), words::app(params) == "claude");
        let server = self.server(&node, &place)?;
        let call = json!({
            "name": params["name"],
            "arguments": params["arguments"],
            "_meta": {"sessionId": params["chat"]["id"]},
        });
        server.call("tools/call", call, TOOL_TIME)
    }

    fn server(&self, node: &Path, place: &Place) -> Result<Arc<Server>, String> {
        let mut servers = self.servers.lock().unwrap();
        if let Some(server) = servers.get(place).filter(|s| s.alive()) {
            server.touch();
            return Ok(server.clone());
        }
        let mut command = self.command(node, "server.mjs", place.1);
        command
            .env("CLAUDE_PROJECT_DIR", &place.0)
            .current_dir(&place.0);
        let server = Arc::new(Server::start(command)?);
        servers.insert(place.clone(), server.clone());
        Ok(server)
    }

    pub fn stop_idle_servers(self: Arc<Self>) {
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            self.servers.lock().unwrap().retain(|_, s| !s.idle());
        });
    }
}

type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Value>>>>>;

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
        server.call("initialize", hello, START_TIME)?;
        server.write(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(server)
    }

    fn write(&self, message: &Value) -> Result<(), String> {
        let mut stdin = self.stdin.lock().unwrap();
        writeln!(stdin, "{message}").map_err(|e| format!("Context Mode stopped: {e}"))
    }

    fn call(&self, method: &str, params: Value, limit: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (asked, answer) = channel();
        let stopped = || "Context Mode stopped; call the tool again".to_string();
        match self.waiting.lock().unwrap().as_mut() {
            Some(waiting) => waiting.insert(id, asked),
            None => return Err(stopped()),
        };
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let mut reply = answer.recv_timeout(limit).map_err(|e| {
            if let Some(waiting) = self.waiting.lock().unwrap().as_mut() {
                waiting.remove(&id);
            }
            match e {
                std::sync::mpsc::RecvTimeoutError::Timeout => "Context Mode took too long".into(),
                std::sync::mpsc::RecvTimeoutError::Disconnected => stopped(),
            }
        })?;
        self.touch();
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
