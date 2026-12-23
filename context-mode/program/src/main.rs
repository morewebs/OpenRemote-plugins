//! RMA's Context Mode plugin: one program RMA starts and talks to over stdio
//! (docs/plugins/protocol.md). It hands each of a chat's tool calls to Context
//! Mode's own hook and server, unmodified in `engine/`, and gives RMA their
//! answers. Whatever goes wrong, the chat goes on as if the plugin were off.

mod engine;
mod node;
mod rules;
mod shell;
mod words;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use engine::{Cancel, Engine};
use node::Node;

/// Within the time RMA gives all plugins over one call.
const HOOK_TIME: Duration = Duration::from_secs(5);
/// How much of it the opening words may wait for Node.
const START_WAIT: Duration = Duration::from_secs(3);
/// Nobody waits for a call that is only written down.
const NOTE_TIME: Duration = Duration::from_secs(30);
/// Calls waiting to be written down; more are dropped.
const NOTE_QUEUE: usize = 256;
/// How long a tool waits for Node when it is still on its way.
const NODE_WAIT: Duration = Duration::from_secs(10);

fn send(message: Value) {
    let mut out = std::io::stdout().lock();
    // A write that fails means RMA is gone; stdin closing ends us.
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn answer(id: &Value, result: Value) {
    send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

/// What a hook gives RMA for one request.
fn hook(
    method: &str,
    params: &Value,
    engine: &Engine,
    notes: &SyncSender<Value>,
) -> Result<Value, &'static str> {
    let until = Instant::now() + HOOK_TIME;
    // RMA may ask while Node is still being found. After an error it asks again
    // with the chat's next message.
    if method == "chat/session_start" && !engine.is_ready(START_WAIT) {
        return Err("Context Mode has no Node to run on yet");
    }
    let Some(payload) = words::payload(method, params) else {
        // A new conversation has nothing to ask, and still its opening words.
        return Ok(words::reply(method, params, None));
    };
    // Context Mode leaves a short output as it is and only remembers the call.
    if method == "chat/tool_end" && !words::may_change(params) {
        let _ = notes.try_send(payload);
        return Ok(json!({}));
    }
    // Context Mode refuses every fetch, in favour of `ctx_index`. That cannot
    // read each page the App can, so a long page is cut afterwards instead.
    if method == "chat/tool_start" && params["tool"]["kind"] == "fetch" {
        return Ok(json!({}));
    }
    let left = until.saturating_duration_since(Instant::now());
    let reply = engine.hook(&payload, left);
    let answer = words::reply(method, params, reply.as_ref());
    // An agent is not sent to a tool that would refuse the call as well.
    if words::advised(params, &answer).is_some_and(|call| !engine.allows(&call, until)) {
        return Ok(json!({}));
    }
    Ok(answer)
}

fn tool(params: &Value, engine: &Engine, cancel: &Cancel) -> Value {
    let said = |text: &str| json!({"content": [{"type": "text", "text": text}], "isError": true});
    match engine.tool(params, NODE_WAIT, cancel) {
        Ok(result) => words::named(&result, words::app(params)),
        Err(why) => said(&why),
    }
}

fn main() {
    // RMA starts a plugin in its own folder.
    let root = std::env::current_dir().unwrap_or_default();
    let data = std::env::var_os("OPENREMOTE_PLUGIN_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("data"));
    let node = Arc::new(Node::default());
    let engine = Arc::new(Engine::new(root.join("engine"), data.clone(), node.clone()));
    engine.clone().stop_idle_servers();

    // One writer, so a chat's calls are remembered in order.
    let (notes, writing) = sync_channel::<Value>(NOTE_QUEUE);
    let writer = engine.clone();
    std::thread::spawn(move || {
        for payload in writing {
            writer.hook(&payload, NOTE_TIME);
        }
    });

    // The tool calls that are running, by RMA's id for each.
    let calls: Arc<Mutex<HashMap<String, Arc<Cancel>>>> = Arc::default();

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            eprintln!("ignored a line that is not JSON");
            continue;
        };
        let method = message["method"].as_str().unwrap_or("").to_string();
        let params = message["params"].take();
        let Some(id) = message.get("id").cloned() else {
            // Nobody waits for that call any more.
            if method == "call/cancelled" {
                let call = calls.lock().unwrap().remove(&params["id"].to_string());
                if let Some(call) = call {
                    call.cancel();
                }
            }
            continue;
        };
        match method.as_str() {
            "initialize" => {
                node.clone().look(data.clone());
                answer(&id, json!({"protocol": 1}));
            }
            "chat/session_start" | "chat/turn_start" | "chat/tool_start" | "chat/tool_end" => {
                let (engine, notes) = (engine.clone(), notes.clone());
                std::thread::spawn(move || match hook(&method, &params, &engine, &notes) {
                    Ok(result) => answer(&id, result),
                    Err(why) => send(json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32000, "message": why}})),
                });
            }
            "tools/call" => {
                let (engine, calls) = (engine.clone(), calls.clone());
                let cancel = Arc::new(Cancel::default());
                calls.lock().unwrap().insert(id.to_string(), cancel.clone());
                std::thread::spawn(move || {
                    let result = tool(&params, &engine, &cancel);
                    calls.lock().unwrap().remove(&id.to_string());
                    answer(&id, result);
                });
            }
            other => send(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("no method {other}")}})),
        }
    }
    // stdin closed: RMA is gone, and the servers end with their own stdin.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_node_no_chat_is_told_of_the_tools() {
        let engine = Engine::new("".into(), "".into(), Arc::default());
        let (notes, _writing) = sync_channel(1);
        for source in ["startup", "resume", "compact"] {
            let params = json!({"chat": {"id": "c", "harness": "codex"}, "source": source});
            assert!(hook("chat/session_start", &params, &engine, &notes).is_err());
        }
        let params = json!({"chat": {"id": "c", "harness": "codex"}, "text": "hi"});
        let said = hook("chat/turn_start", &params, &engine, &notes);
        assert_eq!(said, Ok(json!({})));
    }

    #[test]
    fn a_new_chat_does_not_wait_long_for_node() {
        let engine = Engine::new("".into(), "".into(), Arc::new(Node::looking()));
        let (notes, _writing) = sync_channel(1);
        let params = json!({"chat": {"id": "c", "harness": "codex"}, "source": "startup"});
        let asked = Instant::now();
        assert!(hook("chat/session_start", &params, &engine, &notes).is_err());
        assert!(asked.elapsed() >= START_WAIT && asked.elapsed() < HOOK_TIME);
    }
}
