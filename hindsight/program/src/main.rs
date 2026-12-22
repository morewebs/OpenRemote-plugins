//! RMA's official Hindsight plugin: one program RMA starts and talks to over
//! stdio (docs/plugins/protocol.md). Before a message goes it recalls what
//! earlier chats said about it, after a turn it saves the exchange, and it
//! answers the agent tools in openremote.json.

mod client;
mod memory;
mod project;

use std::io::{BufRead, Write};
use std::sync::mpsc::{sync_channel, TrySendError};
use std::sync::Arc;

use serde_json::{json, Value};

use memory::Memory;

/// Turns waiting to be saved while the server is slow; more are dropped.
const SAVE_QUEUE: usize = 64;

fn send(message: Value) {
    let mut out = std::io::stdout().lock();
    // A write that fails means RMA is gone; stdin closing ends us.
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn answer(id: &Value, result: Value) {
    send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn main() {
    let memory = Arc::new(Memory::default());
    // One saver, so a chat's turns are appended in the order they happened.
    let (save, saving) = sync_channel::<memory::Turn>(SAVE_QUEUE);
    let saver = memory.clone();
    std::thread::spawn(move || {
        for turn in saving {
            if let Err(why) = saver.save(turn) {
                eprintln!("turn not saved: {why}");
            }
        }
    });

    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
            eprintln!("ignored a line that is not JSON");
            continue;
        };
        let method = message["method"].as_str().unwrap_or("").to_string();
        let params = message["params"].take();
        let Some(id) = message.get("id").cloned() else {
            if method == "settings/changed" {
                memory.set_settings(&params["settings"]);
            }
            continue;
        };
        match method.as_str() {
            "initialize" => {
                memory.set_settings(&params["settings"]);
                answer(&id, json!({"protocol": 1}));
            }
            "chat/turn_start" => {
                let memory = memory.clone();
                std::thread::spawn(move || {
                    let reply = match memory.turn_start(&params) {
                        Ok(Some(context)) => json!({"context": context}),
                        Ok(None) => json!({}),
                        Err(why) => {
                            eprintln!("nothing recalled: {why}");
                            json!({})
                        }
                    };
                    answer(&id, reply);
                });
            }
            "chat/turn_end" => {
                if let Some(turn) = memory.turn_end(&params) {
                    if let Err(TrySendError::Full(_)) = save.try_send(turn) {
                        eprintln!("turn not saved: too many are still waiting for the server");
                    }
                }
                answer(&id, json!({}));
            }
            "tools/call" => {
                let memory = memory.clone();
                std::thread::spawn(move || {
                    let (text, failed) = match memory.tool(&params) {
                        Ok(text) => (text, false),
                        Err(why) => (why, true),
                    };
                    answer(
                        &id,
                        json!({"content": [{"type": "text", "text": text}], "isError": failed}),
                    );
                });
            }
            other => send(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("no method {other}")}})),
        }
    }
    // stdin closed: RMA is gone.
}
