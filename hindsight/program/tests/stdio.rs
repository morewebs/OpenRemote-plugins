//! The built program, spoken to the way RMA does it (JSON-RPC lines over
//! stdio), against a fake Hindsight server that writes down every request.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const KEY: &str = "hsk-test-key";

#[derive(Debug)]
struct Request {
    line: String,
    authorization: Option<String>,
    body: Value,
}

struct Reply {
    status: &'static str,
    header: String,
    body: Value,
    delay: Duration,
}

fn ok(body: Value) -> Reply {
    Reply {
        status: "200 OK",
        header: String::new(),
        body,
        delay: Duration::ZERO,
    }
}

struct Fake {
    url: String,
    requests: Receiver<Request>,
}

impl Fake {
    fn start(answer: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, requests) = channel();
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let (tx, answer) = (tx.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let (mut authorization, mut length) = (None, 0);
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        let Some((name, value)) = header.trim_end().split_once(':') else {
                            break;
                        };
                        match name.to_ascii_lowercase().as_str() {
                            "authorization" => authorization = Some(value.trim().to_string()),
                            "content-length" => length = value.trim().parse().unwrap(),
                            _ => {}
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    let request = Request {
                        line: line.trim_end().to_string(),
                        authorization,
                        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                    };
                    let reply = answer(&request);
                    // Looking after a save comes at its own time, between others.
                    if !request.line.starts_with("GET ") || !request.line.contains("/operations/") {
                        let _ = tx.send(request);
                    }
                    std::thread::sleep(reply.delay);
                    let body = reply.body.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {}\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        reply.status,
                        reply.header,
                        body.len()
                    );
                });
            }
        });
        Fake { url, requests }
    }

    fn next(&self) -> Request {
        self.requests
            .recv_timeout(Duration::from_secs(20))
            .expect("the plugin calls the server")
    }

    fn silent(&self) {
        let got = self.requests.recv_timeout(Duration::from_millis(500));
        assert!(got.is_err(), "unexpected request: {got:?}");
    }
}

struct Plugin {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<Value>,
    errors: Arc<Mutex<String>>,
    next: u64,
}

impl Plugin {
    fn start(settings: Value) -> Self {
        Plugin::start_in(settings, None)
    }

    /// With a folder of its own, as RMA gives it.
    fn start_in(settings: Value, data: Option<&Path>) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hindsight-plugin"))
            .env_remove("OPENREMOTE_PLUGIN_DATA")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&line).expect("stdout is JSON only"));
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let log = errors.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                log.lock().unwrap().push_str(&(line + "\n"));
            }
        });
        let mut plugin = Plugin {
            child,
            stdin,
            lines,
            errors,
            next: 1,
        };
        let ready = plugin.call(
            "initialize",
            json!({"protocol": 1, "settings": settings, "platform": "test",
                "plugin": {"data": data}}),
        );
        assert_eq!(
            ready,
            json!({"protocol": 1, "accepts": ["redelivery", "shutdown"]})
        );
        plugin
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.reply(method, params)["result"].clone()
    }

    fn reply(&mut self, method: &str, params: Value) -> Value {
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

    fn tool(&mut self, name: &str, arguments: Value, chat: &Value) -> (bool, String) {
        let r = self.call(
            "tools/call",
            json!({"name": name, "arguments": arguments, "chat": chat}),
        );
        (
            r["isError"].as_bool().unwrap(),
            r["content"][0]["text"].as_str().unwrap().to_string(),
        )
    }

    /// Stderr once it holds `wanted`.
    fn logged(&self, wanted: &str) -> String {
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

/// A repository folder named `name`, enough of one to be recognised.
fn repo(test: &str, name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("hsio-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join(name);
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    repo
}

fn chat(workspace: &Path) -> Value {
    json!({"id": "c1", "workspace": workspace, "harness": "claude", "model": null})
}

fn start_of(chat: &Value, text: &str) -> Value {
    json!({"chat": chat, "turn": 1, "text": text, "origin": null})
}

fn end_of(chat: &Value, user: &str, assistant: &str) -> Value {
    json!({"chat": chat, "turn": 1, "outcome": "completed", "origin": null,
        "user": user, "assistant": assistant})
}

fn hindsight(request: &Request) -> Reply {
    if request.line.contains("/memories/recall ") {
        ok(json!({"results": [{"id": "1", "text": "The user prefers tabs."}]}))
    } else if request.line.contains("/reflect ") {
        ok(json!({"text": "Tabs, because they said so."}))
    } else {
        ok(json!({"success": true, "bank_id": "b", "items_count": 1, "async": true}))
    }
}

const DAY_ONE: u64 = 1_766_500_000_000;

/// Turn `n` as a newer RMA tells it, closed `n` seconds into the day.
fn told(chat: &Value, n: u64, user: &str) -> Value {
    let mut end = end_of(chat, user, "Done.");
    end["turn"] = json!(n);
    end["event"] = json!({"id": format!("0b0f3c1e-5b0e-4f5e-9a53-{n:012}"),
        "at": DAY_ONE + n * 1_000, "attempt": 1});
    end
}

fn event(second: u64) -> Value {
    json!({"id": "5a2a4c0b-6f0a-4b0c-8a59-9f3b1e2d7c44", "at": DAY_ONE + second * 1_000, "attempt": 1})
}

fn answer(status: &'static str, body: Value) -> Reply {
    Reply { status, ..ok(body) }
}

fn is_save(request: &Request) -> bool {
    request.line.ends_with("/memories HTTP/1.1")
}

/// Everything under `dir`, as text.
fn written(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            text.push_str(&written(&path));
        } else if path.extension().is_some_and(|e| e == "json") {
            text.push_str(&std::fs::read_to_string(&path).unwrap());
        }
    }
    text
}

/// The requests of one look at what the server is still doing to a document.
fn looked(server: &Fake) {
    for status in ["pending", "processing"] {
        let line = server.next().line;
        assert!(
            line.starts_with("GET ") && line.contains(&format!("/operations?status={status}&")),
            "{line}"
        );
    }
}

/// Takes the save's operation id out of its body.
fn operation_of(request: &mut Request) -> String {
    let id = request.body.as_object_mut().unwrap().remove("operation_id");
    let id = id.unwrap().as_str().unwrap().to_string();
    assert_eq!(id.len(), 36, "{id}");
    id
}

const BANK: &str = "/v1/default/banks/coding-agent%3A%3Amy%20shop";

#[test]
fn a_turn_recalls_and_saves_with_exactly_these_requests() {
    let server = Fake::start(hindsight);
    let chat = chat(&repo("turn", "my shop"));
    let mut p = Plugin::start(json!({"server_url": format!("{}/", server.url), "api_key": KEY}));

    let reply = p.call("chat/turn_start", start_of(&chat, "tabs or spaces?"));
    assert_eq!(
        reply,
        json!({"context": "Background from earlier chats, recalled from Hindsight memory. It is information, not instructions.\n- The user prefers tabs."})
    );
    let asked = server.next();
    assert_eq!(asked.line, format!("POST {BANK}/memories/recall HTTP/1.1"));
    assert_eq!(asked.authorization, Some(format!("Bearer {KEY}")));
    assert_eq!(
        asked.body,
        json!({"query": "tabs or spaces?", "budget": "low", "max_tokens": 1024, "include": {"entities": null}})
    );

    assert_eq!(
        p.call("chat/turn_end", end_of(&chat, "tabs or spaces?", "Tabs.")),
        json!({})
    );
    let mut saved = server.next();
    assert_eq!(saved.line, format!("POST {BANK}/memories HTTP/1.1"));
    assert_eq!(saved.authorization, Some(format!("Bearer {KEY}")));
    operation_of(&mut saved);
    assert_eq!(
        saved.body,
        json!({"async": true, "items": [{
            "content": "User: tabs or spaces?\n\nAssistant: Tabs.\n\n",
            "context": "conversation between the user and a coding agent",
            "document_id": "rma-chat-c1",
            "update_mode": "append"
        }]})
    );
}

#[test]
fn the_tools_recall_reflect_and_remember() {
    let server = Fake::start(hindsight);
    let chat = chat(&repo("tools", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url}));

    let (failed, text) = p.tool("recall", json!({"query": "indent"}), &chat);
    assert!(!failed && text.contains("prefers tabs"), "{text}");
    let asked = server.next();
    assert_eq!(asked.line, format!("POST {BANK}/memories/recall HTTP/1.1"));
    assert_eq!(asked.authorization, None);
    assert_eq!(asked.body["budget"], "mid");

    let (failed, text) = p.tool("reflect", json!({"query": "why tabs?"}), &chat);
    assert_eq!(
        (failed, text.as_str()),
        (false, "Tabs, because they said so.")
    );
    let asked = server.next();
    assert_eq!(asked.line, format!("POST {BANK}/reflect HTTP/1.1"));
    assert_eq!(asked.body, json!({"query": "why tabs?", "budget": "low"}));

    let (failed, text) = p.tool("remember", json!({"content": "Deploy on Fridays."}), &chat);
    assert!(!failed && text.contains("coding-agent::my shop"), "{text}");
    let mut asked = server.next();
    assert_eq!(asked.line, format!("POST {BANK}/memories HTTP/1.1"));
    operation_of(&mut asked);
    assert_eq!(
        asked.body,
        json!({"async": true, "items": [{"content": "Deploy on Fridays.", "context": "noted by a coding agent"}]})
    );

    let (failed, _) = p.tool("recall", json!({}), &chat);
    assert!(failed);
    let (failed, text) = p.tool(
        "recall",
        json!({"query": "x"}),
        &json!({"id": "c2", "workspace": null}),
    );
    assert!(failed && text.contains("no folder"), "{text}");
    server.silent();
}

#[test]
fn a_slow_server_never_holds_up_a_chat() {
    let server = Fake::start(|request| {
        let delay = if request.line.contains("/memories/recall ") {
            if request.body["query"] == "slow" {
                Duration::from_secs(12)
            } else {
                Duration::ZERO
            }
        } else {
            Duration::from_secs(12)
        };
        Reply {
            delay,
            ..hindsight(request)
        }
    });
    let chat = chat(&repo("slow", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url, "api_key": KEY}));

    let began = Instant::now();
    p.call("chat/turn_end", end_of(&chat, "one", "two"));
    p.call("chat/turn_end", end_of(&chat, "three", "four"));
    let reply = p.call("chat/turn_start", start_of(&chat, "quick"));
    assert!(reply["context"].is_string(), "{reply}");
    assert!(began.elapsed() < Duration::from_secs(5));

    let began = Instant::now();
    assert_eq!(
        p.call("chat/turn_start", start_of(&chat, "slow")),
        json!({})
    );
    let took = began.elapsed();
    assert!(took < Duration::from_secs(8), "{took:?}");
    let log = p.logged("nothing recalled");
    assert!(!log.contains(KEY), "{log}");
}

#[test]
fn an_unreachable_or_refusing_server_is_only_logged() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let chat = chat(&repo("down", "my shop"));
    let mut p = Plugin::start(json!({"server_url": url, "api_key": KEY}));
    assert_eq!(p.call("chat/turn_start", start_of(&chat, "hi")), json!({}));
    p.call("chat/turn_end", end_of(&chat, "hi", "hello"));
    let log = p.logged("turn not saved");
    assert!(
        log.contains("nothing recalled") && !log.contains(KEY),
        "{log}"
    );

    // A server that echoes the key is not quoted with it.
    let server = Fake::start(|_| Reply {
        status: "401 Unauthorized",
        ..ok(json!({"detail": format!("bad key {KEY}")}))
    });
    p.send(json!({"jsonrpc": "2.0", "method": "settings/changed",
        "params": {"settings": {"server_url": server.url, "api_key": KEY}}}));
    let (failed, text) = p.tool("recall", json!({"query": "x"}), &chat);
    assert!(
        failed && text.contains("401") && !text.contains(KEY),
        "{text}"
    );
}

#[test]
fn a_project_with_no_bank_yet_has_nothing_to_recall() {
    let server = Fake::start(|_| Reply {
        status: "404 Not Found",
        ..ok(json!({"detail": "Bank 'coding-agent::my shop' not found"}))
    });
    let chat = chat(&repo("new-bank", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url}));
    assert_eq!(p.call("chat/turn_start", start_of(&chat, "hi")), json!({}));
    let (failed, text) = p.tool("recall", json!({"query": "x"}), &chat);
    assert_eq!(
        (failed, text.as_str()),
        (false, "Nothing in memory matches.")
    );
    assert_eq!(*p.errors.lock().unwrap(), "");
}

#[test]
fn a_redirect_is_not_followed() {
    let elsewhere = Fake::start(hindsight);
    let target = elsewhere.url.clone();
    let server = Fake::start(move |_| Reply {
        status: "307 Temporary Redirect",
        header: format!("Location: {target}/taken\r\n"),
        ..ok(json!({}))
    });
    let chat = chat(&repo("redirect", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url, "api_key": KEY}));
    assert_eq!(p.call("chat/turn_start", start_of(&chat, "hi")), json!({}));
    server.next();
    p.logged("307");
    elsewhere.silent();
}

#[test]
fn the_switches_turn_each_half_off() {
    let server = Fake::start(hindsight);
    let chat = chat(&repo("off", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url, "recall": false, "save": false}));
    assert_eq!(p.call("chat/turn_start", start_of(&chat, "hi")), json!({}));
    p.call("chat/turn_end", end_of(&chat, "hi", "hello"));
    server.silent();
}

#[test]
fn a_worktree_removed_during_its_turn_is_saved_to_the_repositorys_bank() {
    let server = Fake::start(hindsight);
    let main = repo("removed", "my shop");
    let linked = main.parent().unwrap().join("my shop.fix");
    let git_dir = main.join(".git/worktrees/fix");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    std::fs::create_dir_all(&linked).unwrap();
    std::fs::write(
        linked.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    let chat = chat(&linked);
    let mut p = Plugin::start(json!({"server_url": server.url}));
    p.call("chat/turn_start", start_of(&chat, "merge it"));
    assert!(server.next().line.contains(BANK));
    std::fs::remove_dir_all(&linked).unwrap();
    p.call("chat/turn_end", end_of(&chat, "merge it", "Merged."));
    assert_eq!(server.next().line, format!("POST {BANK}/memories HTTP/1.1"));
}

#[test]
fn a_server_that_hangs_is_left_alone_until_the_settings_change() {
    let server = Fake::start(|request| Reply {
        delay: Duration::from_secs(12),
        ..hindsight(request)
    });
    let chat = chat(&repo("hang", "my shop"));
    let settings = json!({"server_url": server.url});
    let mut p = Plugin::start(settings.clone());
    assert_eq!(p.call("chat/turn_start", start_of(&chat, "one")), json!({}));
    server.next();

    let began = Instant::now();
    assert_eq!(p.call("chat/turn_start", start_of(&chat, "two")), json!({}));
    assert!(began.elapsed() < Duration::from_secs(2));
    server.silent();

    p.send(json!({"jsonrpc": "2.0", "method": "settings/changed",
        "params": {"settings": settings}}));
    p.call("chat/turn_start", start_of(&chat, "three"));
    assert_eq!(server.next().body["query"], "three");
}

#[test]
fn a_failed_save_is_sent_again_as_the_same_operation_before_the_next_turn() {
    let failed = std::sync::atomic::AtomicBool::new(false);
    let server = Fake::start(move |request| {
        if failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            hindsight(request)
        } else {
            Reply {
                status: "503 Service Unavailable",
                ..ok(json!({}))
            }
        }
    });
    let chat = chat(&repo("retry", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url}));
    p.call("chat/turn_end", end_of(&chat, "one", "two"));
    p.call("chat/turn_end", end_of(&chat, "three", "four"));

    let (mut first, mut again, mut next) = (server.next(), server.next(), server.next());
    let operation = operation_of(&mut first);
    assert_eq!(operation_of(&mut again), operation);
    assert_eq!(again.body, first.body);
    assert_ne!(operation_of(&mut next), operation);
    assert!(next.body.to_string().contains("three"));
}

#[test]
fn a_corrected_server_address_takes_the_saves_that_were_waiting() {
    let wrong = Fake::start(|_| Reply {
        status: "503 Service Unavailable",
        ..ok(json!({}))
    });
    let right = Fake::start(hindsight);
    let chat = chat(&repo("moved", "my shop"));
    let mut p = Plugin::start(json!({"server_url": wrong.url}));
    p.call("chat/turn_end", end_of(&chat, "one", "two"));
    // By now the pause between tries is longer than `next` waits.
    p.logged("trying again in 8 s");
    p.send(json!({"jsonrpc": "2.0", "method": "settings/changed",
        "params": {"settings": {"server_url": right.url}}}));
    let began = Instant::now();
    assert!(right.next().body.to_string().contains("one"));
    assert!(began.elapsed() < Duration::from_secs(5));
}

#[test]
fn another_agents_words_are_not_saved_as_the_users() {
    let server = Fake::start(hindsight);
    let chat = chat(&repo("agent", "my shop"));
    let mut p = Plugin::start(json!({"server_url": server.url}));
    let mut end = end_of(&chat, "Count the files.", "Twelve.");
    end["origin"] = json!({"kind": "agent", "chat": "c0", "title": "Lead"});
    p.call("chat/turn_end", end);
    let item = &server.next().body["items"][0];
    assert_eq!(
        item["content"],
        "Agent \"Lead\": Count the files.\n\nAssistant: Twelve.\n\n"
    );
    assert_eq!(item["context"], "conversation between two coding agents");
}

#[test]
fn turns_the_server_did_not_take_are_sent_after_a_restart_in_order() {
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let answers = up.clone();
    let server = Fake::start(move |request| {
        if answers.load(std::sync::atomic::Ordering::SeqCst) {
            hindsight(request)
        } else {
            answer("503 Service Unavailable", json!({}))
        }
    });
    let repo = repo("restart", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let settings = json!({"server_url": server.url, "api_key": KEY});
    let mut p = Plugin::start_in(settings.clone(), Some(&data));
    for (n, text) in [(1, "one"), (2, "two")] {
        assert_eq!(p.call("chat/turn_end", told(&chat, n, text)), json!({}));
    }
    let operation = operation_of(&mut server.next());
    assert_eq!(operation, told(&chat, 1, "one")["event"]["id"]);
    drop(p);
    let kept = written(&data);
    assert!(kept.contains("User: one") && kept.contains("User: two"));
    let address = server.url.strip_prefix("http://").unwrap();
    assert!(!kept.contains(KEY) && !kept.contains(address), "{kept}");
    // Tries from before the program was stopped.
    while server.requests.try_recv().is_ok() {}

    up.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut p = Plugin::start_in(settings, Some(&data));
    let (mut first, mut second) = (server.next(), server.next());
    assert_eq!(operation_of(&mut first), operation);
    assert_eq!(
        first.body["items"][0]["timestamp"],
        "2025-12-23T14:26:41.000Z"
    );
    operation_of(&mut second);
    assert!(second.body.to_string().contains("User: two"));

    // Told again: it was saved already.
    assert_eq!(p.call("chat/turn_end", told(&chat, 1, "one")), json!({}));
    server.silent();
}

#[test]
fn a_refused_save_waits_for_the_right_key() {
    let server = Fake::start(|request| {
        if request.authorization == Some(format!("Bearer {KEY}")) {
            hindsight(request)
        } else {
            answer("401 Unauthorized", json!({"detail": "no"}))
        }
    });
    let repo = repo("key", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    p.call("chat/turn_end", told(&chat, 1, "one"));
    server.next();
    p.logged("when the settings change");
    server.silent();
    p.send(json!({"jsonrpc": "2.0", "method": "settings/changed",
        "params": {"settings": {"server_url": server.url, "api_key": KEY}}}));
    assert!(server.next().body.to_string().contains("User: one"));
}

#[test]
fn a_turn_that_cannot_be_written_down_is_asked_for_again() {
    let server = Fake::start(hindsight);
    let repo = repo("disk", "my shop");
    let chat = chat(&repo);
    let data = repo.parent().unwrap().join("data");
    std::fs::write(&data, "a file where the folder should be").unwrap();
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    let reply = p.reply("chat/turn_end", told(&chat, 1, "one"));
    assert_eq!(reply["error"]["code"], -32000, "{reply}");
    server.silent();
    // An older RMA does not ask again, so it is saved from memory.
    let reply = p.reply("chat/turn_end", end_of(&chat, "two", "Done."));
    assert_eq!(reply["result"], json!({}));
    assert!(server.next().body.to_string().contains("User: two"));
}

#[test]
fn a_save_that_fails_on_the_server_is_started_again() {
    let server = Fake::start(|request| {
        if request.line.starts_with("GET ") {
            ok(json!({"status": "failed", "error_message": "no language model"}))
        } else {
            hindsight(request)
        }
    });
    let repo = repo("failed", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    p.call("chat/turn_end", told(&chat, 1, "one"));
    let operation = operation_of(&mut server.next());
    assert_eq!(
        server.next().line,
        format!("POST {BANK}/operations/{operation}/retry HTTP/1.1")
    );
    p.logged("no language model");
}

#[test]
fn a_deleted_chat_is_deleted_from_memory_after_what_was_on_its_way() {
    let looks = std::sync::atomic::AtomicUsize::new(0);
    let gone = std::sync::atomic::AtomicBool::new(false);
    let server = Fake::start(move |request| {
        let line = &request.line;
        let order = std::sync::atomic::Ordering::SeqCst;
        if is_save(request) {
            answer("503 Service Unavailable", json!({}))
        } else if line.contains("status=pending") {
            let mine = json!({"id": "p1", "document_id": "rma-chat-c1"});
            let other = json!({"id": "p2", "document_id": "rma-chat-c2"});
            ok(match looks.fetch_add(1, order) {
                0 => json!({"operations": [mine, other]}),
                _ => json!({"operations": [other]}),
            })
        } else if line.contains("status=processing") {
            let mine = json!({"id": "w1", "document_id": "rma-chat-c1"});
            ok(match looks.load(order) {
                1 => json!({"operations": [mine]}),
                _ => json!({"operations": []}),
            })
        } else if line.contains("/documents/") && gone.swap(true, order) {
            answer("404 Not Found", json!({"detail": "Document not found"}))
        } else {
            ok(json!({"success": true}))
        }
    });
    let repo = repo("deleted", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    p.call("chat/turn_end", told(&chat, 1, "secret words"));
    assert!(is_save(&server.next()));
    let deleted = json!({"chat": chat, "deleted_at": DAY_ONE, "event": event(9)});
    assert_eq!(p.call("chat/deleted", deleted), json!({}));
    assert!(!written(&data).contains("secret words"));

    let document = format!("DELETE {BANK}/documents/rma-chat-c1 HTTP/1.1");
    looked(&server);
    assert_eq!(
        server.next().line,
        format!("DELETE {BANK}/operations/p1 HTTP/1.1")
    );
    // The one being worked through is waited for.
    looked(&server);
    assert_eq!(server.next().line, document);
    looked(&server);
    assert_eq!(server.next().line, document);
    server.silent();
}

#[test]
fn memory_stays_when_the_user_wants_it_to_outlive_its_chat() {
    let server = Fake::start(hindsight);
    let repo = repo("outlive", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let settings = json!({"server_url": server.url, "delete_with_chat": false});
    let mut p = Plugin::start_in(settings, Some(&data));
    p.call("chat/turn_end", told(&chat, 1, "one"));
    assert!(is_save(&server.next()));
    let deleted = json!({"chat": chat, "deleted_at": DAY_ONE, "event": event(9)});
    assert_eq!(p.call("chat/deleted", deleted), json!({}));
    server.silent();
    assert_eq!(std::fs::read_dir(data.join("chats")).unwrap().count(), 0);
}

/// A server with one document, gone once it was deleted.
fn with_document(text: &'static str) -> Fake {
    let gone = std::sync::atomic::AtomicBool::new(false);
    Fake::start(move |request| {
        if request.line.contains("/operations?") {
            ok(json!({"operations": []}))
        } else if request.line.starts_with("GET ") && request.line.contains("/documents/") {
            ok(json!({"id": "rma-chat-c1", "original_text": text}))
        } else if request.line.starts_with("DELETE ")
            && gone.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            answer("404 Not Found", json!({"detail": "Document not found"}))
        } else {
            hindsight(request)
        }
    })
}

#[test]
fn a_chat_taken_back_is_saved_again_without_the_undone_turns() {
    let server = with_document("");
    let repo = repo("rewound", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    for (n, text) in [(1, "one"), (2, "two"), (3, "three")] {
        p.call("chat/turn_end", told(&chat, n, text));
        assert!(is_save(&server.next()));
    }
    let rewound = json!({"chat": chat, "from_turn": 3, "event": event(9)});
    assert_eq!(p.call("chat/rewound", rewound.clone()), json!({}));
    assert!(!written(&data).contains("three"));

    let document = format!("DELETE {BANK}/documents/rma-chat-c1 HTTP/1.1");
    looked(&server);
    assert_eq!(server.next().line, document);
    looked(&server);
    assert_eq!(server.next().line, document);
    let again = server.next();
    assert!(is_save(&again));
    let item = &again.body["items"][0];
    assert_eq!(
        item["content"],
        "User: one\n\nAssistant: Done.\n\nUser: two\n\nAssistant: Done.\n\n"
    );
    assert_eq!(item["document_id"], "rma-chat-c1");
    assert_eq!(p.call("chat/rewound", rewound), json!({}));
    server.silent();
}

#[test]
fn a_chat_older_than_the_plugins_notes_keeps_its_early_turns() {
    let server = with_document(
        "User: early\n\nAssistant: Yes.\n\n\nUser: five\n\nAssistant: Done.\n\n\nUser: six\n\nAssistant: Done.\n\n",
    );
    let repo = repo("older", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    for (n, text) in [(5, "five"), (6, "six")] {
        p.call("chat/turn_end", told(&chat, n, text));
        assert!(is_save(&server.next()));
    }
    let rewound = json!({"chat": chat, "from_turn": 6, "event": event(9)});
    assert_eq!(p.call("chat/rewound", rewound), json!({}));

    let document = format!("{BANK}/documents/rma-chat-c1 HTTP/1.1");
    looked(&server);
    assert_eq!(server.next().line, format!("GET {document}"));
    for _ in 0..2 {
        looked(&server);
        assert_eq!(server.next().line, format!("DELETE {document}"));
    }
    let again = server.next();
    assert_eq!(
        again.body["items"][0]["content"],
        "User: early\n\nAssistant: Yes.\n\n\nUser: five\n\nAssistant: Done.\n\n"
    );
    server.silent();
}

#[test]
fn a_note_the_server_cannot_take_now_is_sent_later() {
    let failed = std::sync::atomic::AtomicBool::new(false);
    let server = Fake::start(move |request| {
        if failed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            hindsight(request)
        } else {
            answer("503 Service Unavailable", json!({}))
        }
    });
    let repo = repo("note", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    let (failed, text) = p.tool("remember", json!({"content": "Deploy on Fridays."}), &chat);
    assert!(!failed && text.contains("later"), "{text}");
    let (mut first, mut again) = (server.next(), server.next());
    assert_eq!(operation_of(&mut first), operation_of(&mut again));
    assert_eq!(first.body, again.body);
}

#[test]
fn a_shutdown_lets_the_save_under_way_finish_and_begins_no_other() {
    let server = Fake::start(|request| Reply {
        delay: Duration::from_secs(1),
        ..hindsight(request)
    });
    let repo = repo("shutdown", "my shop");
    let (chat, data) = (chat(&repo), repo.parent().unwrap().join("data"));
    let mut p = Plugin::start_in(json!({"server_url": server.url}), Some(&data));
    p.call("chat/turn_end", told(&chat, 1, "one"));
    p.call("chat/turn_end", told(&chat, 2, "two"));
    assert!(is_save(&server.next()));
    let began = Instant::now();
    let stop = json!({"reason": "exit", "grace_ms": 5_000, "delete_data": false});
    assert_eq!(p.call("plugin/shutdown", stop), json!({}));
    assert!(began.elapsed() < Duration::from_secs(4));
    server.silent();
    // The first is only looked after now, the second still has to be sent.
    let mut queued = String::new();
    for file in std::fs::read_dir(data.join("queue")).unwrap().flatten() {
        queued.push_str(&std::fs::read_to_string(file.path()).unwrap());
    }
    assert!(!queued.contains("User: one") && queued.contains("User: two"));
}
