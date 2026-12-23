//! RMA's official Hindsight plugin: one program RMA starts and talks to over
//! stdio (docs/plugins/protocol.md). Before a message goes it recalls what
//! earlier chats said about it, after a turn it saves the exchange, when a chat
//! is deleted or taken back its memory follows, and it answers the agent tools
//! in openremote.json. It can also install and run the server itself.

mod chats;
mod client;
mod fetch;
mod files;
mod install;
mod memory;
mod processes;
mod project;
mod queue;
mod server;
mod status;

use std::io::{BufRead, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use memory::Memory;
use server::{Leaving, Reason};

/// Chats whose saves go to the server side by side.
const SENDERS: usize = 4;
/// What a save under way gets to finish when RMA stops us. One that does not
/// is sent again after the next start.
const LAST_SAVES: Duration = Duration::from_secs(2);
/// What is left of RMA's time for our answer and our own end.
const TO_ANSWER: Duration = Duration::from_millis(500);
/// Stopping the server when RMA went without a word.
const LAST_STOP: Duration = Duration::from_secs(10);

fn send(message: Value) {
    let mut out = std::io::stdout().lock();
    // A write that fails means RMA is gone; stdin closing ends us.
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn answer(id: &Value, result: Value) {
    send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn refuse(id: &Value, code: i64, why: &str) {
    send(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": why}}));
}

/// `{}` says RMA need not tell us again, an error that it must.
fn noted(id: &Value, done: Result<(), String>) {
    match done {
        Ok(()) => answer(id, json!({})),
        Err(why) => {
            eprintln!("{why}");
            refuse(id, -32000, &why);
        }
    }
}

/// Saves what can still be saved, then stops the server on this computer if it
/// is not to go on.
fn leave(memory: &Memory, params: &Value) {
    let grace = params["grace_ms"].as_u64().map(Duration::from_millis);
    let grace = grace.unwrap_or(LAST_STOP);
    let until = Instant::now() + grace.saturating_sub(TO_ANSWER);
    memory.queue.stop(LAST_SAVES.min(grace / 2));
    memory.local.leave(Leaving {
        reason: match params["reason"].as_str() {
            Some("disabled") => Reason::Disabled,
            Some("updated") => Reason::Updated,
            Some("removed") => Reason::Removed,
            _ => Reason::Exit,
        },
        delete_data: params["delete_data"] == true,
        until,
    });
}

fn main() {
    processes::keep_pipes_private();
    let memory = Arc::new(Memory::default());
    for _ in 0..SENDERS {
        let memory = memory.clone();
        std::thread::spawn(move || memory.queue.work());
    }
    // Whether the server is looked after, and whether we were told to leave.
    let (mut begun, mut left) = (false, false);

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
                memory.open(&params);
                memory.set_settings(&params["settings"]);
                answer(
                    &id,
                    json!({"protocol": 1, "accepts": ["redelivery", "shutdown"]}),
                );
                // After the answer, since both tell RMA how they fare.
                if !std::mem::replace(&mut begun, true) {
                    let (local, remote) = (memory.clone(), memory.clone());
                    std::thread::spawn(move || local.keep_local());
                    std::thread::spawn(move || remote.watch_remote());
                }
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
            // These only touch the disk, so they are done here, in the order
            // they came.
            "chat/turn_end" => noted(&id, memory.turn_end(&params)),
            "chat/deleted" => noted(&id, memory.chat_deleted(&params)),
            "chat/rewound" => noted(&id, memory.chat_rewound(&params)),
            "plugin/shutdown" => {
                left = true;
                leave(&memory, &params);
                answer(&id, json!({}));
            }
            "action/run" => {
                let memory = memory.clone();
                std::thread::spawn(move || {
                    match memory.action(params["id"].as_str().unwrap_or("")) {
                        Ok(message) => answer(&id, json!({"message": message})),
                        Err(why) => refuse(&id, -32000, &why),
                    }
                });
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
            other => refuse(&id, -32601, &format!("no method {other}")),
        }
    }
    // stdin closed: RMA is gone. Without a word, if it crashed.
    if begun && !left {
        leave(&memory, &json!({"reason": "exit"}));
    }
}
