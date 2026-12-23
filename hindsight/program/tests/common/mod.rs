//! The built program, spoken to the way RMA does it.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub struct Plugin {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    statuses: Receiver<Value>,
    pub errors: Arc<Mutex<String>>,
    next: u64,
}

impl Plugin {
    pub fn start(settings: Value) -> Self {
        Plugin::start_in(settings, None)
    }

    /// With a folder of its own, as RMA gives it.
    pub fn start_in(settings: Value, data: Option<&Path>) -> Self {
        Plugin::start_with(settings, json!({"data": data}), &[])
    }

    /// `plugin` is what RMA says about the install; `environment` is added.
    pub fn start_with(settings: Value, plugin: Value, environment: &[(&str, &Path)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hindsight-plugin"))
            .env_remove("OPENREMOTE_PLUGIN_DATA")
            .envs(environment.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let ((tx, lines), (told, statuses)) = (channel(), channel());
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let message: Value = serde_json::from_str(&line).expect("stdout is JSON only");
                let _ = match message["method"].as_str() {
                    Some("status") => told.send(message["params"].clone()),
                    _ => tx.send(message),
                };
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let log = errors.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                log.lock().unwrap().push_str(&(line + "\n"));
            }
        });
        let mut started = Plugin {
            child,
            stdin: Some(stdin),
            lines,
            statuses,
            errors,
            next: 1,
        };
        let ready = started.call(
            "initialize",
            json!({"protocol": 1, "settings": settings, "platform": "test",
                "plugin": plugin}),
        );
        assert_eq!(
            ready,
            json!({"protocol": 1, "accepts": ["redelivery", "shutdown"]})
        );
        started
    }

    pub fn send(&mut self, message: Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    pub fn call(&mut self, method: &str, params: Value) -> Value {
        self.reply(method, params)["result"].clone()
    }

    pub fn reply(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let reply = self
            .lines
            .recv_timeout(Duration::from_secs(20))
            .expect("the plugin answers");
        assert_eq!(reply["id"], json!(id), "{reply}");
        reply
    }

    pub fn tool(&mut self, name: &str, arguments: Value, chat: &Value) -> (bool, String) {
        let r = self.call(
            "tools/call",
            json!({"name": name, "arguments": arguments, "chat": chat}),
        );
        (
            r["isError"].as_bool().unwrap(),
            r["content"][0]["text"].as_str().unwrap().to_string(),
        )
    }

    /// The next status in this state, whatever came before it.
    pub fn status(&self, state: &str, wait: Duration) -> Value {
        let until = Instant::now() + wait;
        let mut last = Value::Null;
        while let Ok(status) = self
            .statuses
            .recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            if status["state"] == state {
                return status;
            }
            last = status;
        }
        let log = self.errors.lock().unwrap();
        panic!("no status {state}, the last was {last}: {log}");
    }

    pub fn action(&mut self, id: &str) -> Value {
        self.reply("action/run", json!({"id": id}))
    }

    /// Ends it the way RMA does.
    pub fn shut_down(mut self, reason: &str, delete_data: bool) {
        let grace = if reason == "exit" { 5_000 } else { 60_000 };
        let asked = json!({"reason": reason, "grace_ms": grace, "delete_data": delete_data});
        self.send(
            json!({"jsonrpc": "2.0", "id": "end", "method": "plugin/shutdown", "params": asked}),
        );
        let answer = self.lines.recv_timeout(Duration::from_millis(grace));
        assert_eq!(answer.expect("the plugin answers")["id"], "end");
    }

    /// Closes stdin without a word, as a crashed RMA does, and waits.
    pub fn hang_up(mut self) {
        self.stdin = None;
        self.child.wait().unwrap();
    }

    /// Stderr once it holds `wanted`.
    pub fn logged(&self, wanted: &str) -> String {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let log = self.errors.lock().unwrap().clone();
            if log.contains(wanted) {
                return log;
            }
            assert!(Instant::now() < until, "no {wanted:?} in: {log}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
