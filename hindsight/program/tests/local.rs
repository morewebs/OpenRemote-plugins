//! The memory server on this computer, installed, started and stopped by the
//! built program, with stand-ins for uv, the server and its database
//! (examples/fake_engine.rs).

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::Plugin;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SOON: Duration = Duration::from_secs(60);
const VERSION: &str = "1.4.1";

fn sha256(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// Serves the folder's files; one named `slow…` never ends.
fn serve(folder: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let folder = folder.clone();
            std::thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let line = lines.next().unwrap().unwrap();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                let name = line.split([' ', '/']).nth(2).unwrap().to_string();
                let body = std::fs::read(folder.join(&name)).unwrap();
                let slow = name.starts_with("slow");
                let length = body.len() + if slow { 1_000_000 } else { 0 };
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
                while slow && stream.write_all(b".").is_ok() {
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
    });
    url
}

/// One computer: its shared folder, and where the pieces come from.
struct Computer {
    root: PathBuf,
    url: String,
}

impl Computer {
    fn new(test: &str) -> Self {
        let root = std::env::temp_dir().join(format!("hsl-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let files = root.join("files");
        std::fs::create_dir_all(files.join("uv-any")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let built = Path::new(env!("CARGO_BIN_EXE_hindsight-plugin"));
        let exe = std::env::consts::EXE_SUFFIX;
        let fake = built.with_file_name("examples");
        let fake = fake.join(format!("fake_engine{exe}"));
        // As uv's own archives are made for each system.
        let packed = if cfg!(windows) {
            std::fs::copy(&fake, files.join("uv.exe")).unwrap();
            let tar = Path::new(&std::env::var("SystemRoot").unwrap()).join("System32/tar.exe");
            Command::new(tar)
                .args(["-a", "-cf", "uv.zip", "uv.exe"])
                .current_dir(&files)
                .status()
        } else {
            std::fs::copy(&fake, files.join("uv-any/uv")).unwrap();
            Command::new("tar")
                .args(["-czf", "uv.tar.gz", "uv-any"])
                .current_dir(&files)
                .status()
        };
        assert!(packed.unwrap().success());
        std::fs::write(files.join("model"), "a model").unwrap();
        std::fs::write(files.join("slow-model"), "a model").unwrap();
        let computer = Computer {
            url: serve(files),
            root,
        };
        computer.models("model", &sha256(b"a model"));
        computer
    }

    /// What there is to download: uv, and this as the only model.
    fn models(&self, file: &str, hash: &str) {
        let uv = if cfg!(windows) { "uv.zip" } else { "uv.tar.gz" };
        let bytes = std::fs::read(self.root.join("files").join(uv)).unwrap();
        let sources = json!({
            "uv": {"url": format!("{}/{uv}", self.url), "sha256": sha256(&bytes)},
            "models": [["models/one/model.onnx",
                {"url": format!("{}/{file}", self.url), "sha256": hash}]],
        });
        std::fs::write(self.root.join("sources.json"), sources.to_string()).unwrap();
    }

    fn shared(&self) -> PathBuf {
        self.root.join("shared")
    }

    /// `install` names one of several installs of the plugin.
    fn plugin(&self, install: &str, more: Value) -> Plugin {
        let mut settings = json!({"server": "local", "bank": "one"});
        for (key, value) in more.as_object().unwrap() {
            settings[key] = value.clone();
        }
        let (sources, home) = (self.root.join("sources.json"), self.root.join("home"));
        Plugin::start_with(
            settings,
            json!({"data": self.root.join(install), "shared_data": self.shared()}),
            &[
                ("HINDSIGHT_TEST_SOURCES", &sources),
                ("HOME", &home),
                ("USERPROFILE", &home),
            ],
        )
    }

    fn installed(&self, more: Value) -> Plugin {
        let mut p = self.plugin("data", more);
        p.status("needs_setup", SOON);
        assert!(p.action("install")["result"]["message"].is_string());
        p.status("ready", SOON);
        p
    }

    fn server(&self) -> Value {
        let file = std::fs::read(self.shared().join("server.json")).unwrap();
        serde_json::from_slice(&file).unwrap()
    }

    fn is_up(&self) -> bool {
        let port = self.server()["port"].as_u64().unwrap() as u16;
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.shared().join(path)).unwrap_or_default()
    }

    /// Waits for a file in the shared folder to hold `wanted`.
    fn holds(&self, path: &str, wanted: &str) {
        let until = Instant::now() + SOON;
        while !self.read(path).contains(wanted) {
            assert!(Instant::now() < until, "no {wanted:?} in {path}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn turn(n: u64, user: &str) -> Value {
    json!({"chat": {"id": "c1", "workspace": null}, "turn": n, "outcome": "completed",
        "origin": null, "user": user, "assistant": "Done.",
        "event": {"id": format!("0b0f3c1e-5b0e-4f5e-9a53-{n:012}"), "at": 1_766_500_000_000_u64 + n, "attempt": 1}})
}

#[test]
fn nothing_is_installed_until_asked_and_what_was_said_meanwhile_is_saved() {
    let computer = Computer::new("install");
    let mut p = computer.plugin("data", json!({}));
    let status = p.status("needs_setup", SOON);
    assert_eq!(status["actions"], json!(["install"]), "{status}");
    assert_eq!(p.call("chat/turn_end", turn(1, "one")), json!({}));
    let asked = json!({"chat": {"id": "c1", "workspace": null}, "turn": 2, "text": "tabs?"});
    assert_eq!(p.call("chat/turn_start", asked.clone()), json!({}));
    assert!(!computer.shared().join(format!("engine-{VERSION}")).exists());

    assert!(p.action("install")["result"]["message"].is_string());
    let working = p.status("working", SOON);
    assert_eq!(working["actions"], json!(["cancel"]), "{working}");
    p.status("ready", SOON);
    computer.holds("pg/saved.log", "User: one");
    let reply = p.call("chat/turn_start", asked);
    assert!(reply.to_string().contains("prefers tabs"), "{reply}");
    // Without a model it can't reflect, and says what to do.
    let (failed, text) = p.tool("reflect", json!({"query": "why"}), &json!({"id": "c1"}));
    assert!(failed && text.contains("Settings"), "{text}");
    let said = p.action("install")["result"]["message"].to_string();
    assert!(said.contains("already installed"), "{said}");
    // What installed it is gone, and no key is in a place others can read.
    assert!(!computer.shared().join("installing").exists());
    let key = computer.server()["key"].as_str().unwrap().to_string();
    assert!(!p.errors.lock().unwrap().contains(&key));

    let id = computer.server()["id"].clone();
    p.shut_down("exit", false);
    assert!(!computer.is_up());
    assert!(computer.read("pg0-calls.log").contains("stop --name rma-"));

    let p = computer.plugin("data", json!({}));
    p.status("ready", SOON);
    assert_eq!(computer.server()["id"], id);
    p.shut_down("disabled", false);
    assert!(!computer.is_up());
}

#[test]
fn a_wrong_download_or_a_cancelled_one_leaves_nothing_half_installed() {
    let computer = Computer::new("wrong");
    computer.models("model", &sha256(b"another model"));
    let mut p = computer.plugin("data", json!({}));
    p.status("needs_setup", SOON);
    assert_eq!(p.action("cancel")["error"]["code"], -32000);
    p.action("install");
    let status = p.status("error", SOON);
    let detail = status["detail"].as_str().unwrap();
    assert!(detail.contains("not the file it should be"), "{detail}");
    assert_eq!(status["actions"], json!(["install"]));
    let engine = computer.shared().join(format!("engine-{VERSION}"));
    assert!(!engine.exists());

    computer.models("slow-model", &sha256(b"a model"));
    p.action("install");
    let until = Instant::now() + SOON;
    let part = computer.shared().join("models/one/model.onnx.part");
    while !part.exists() {
        assert!(Instant::now() < until, "the download begins");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(p.action("cancel")["result"]["message"].is_string());
    p.status("needs_setup", SOON);
    assert!(!engine.exists() && !part.exists());

    computer.models("model", &sha256(b"a model"));
    p.action("install");
    p.status("ready", SOON);
}

#[test]
fn a_server_that_is_to_go_on_is_found_again() {
    let computer = Computer::new("goes-on");
    let keep = json!({"keep_running": true});
    let p = computer.installed(keep.clone());
    let running = computer.server()["running"].clone();
    // A computer that holds programs together may refuse to let it go on.
    let stays = running["stays"] == true;
    p.shut_down("exit", false);
    assert_eq!(computer.is_up(), stays);

    let p = computer.plugin("data", keep);
    p.status("ready", SOON);
    if stays {
        assert_eq!(computer.server()["running"], running);
    }
    p.shut_down("updated", false);
    assert!(computer.is_up());

    let p = computer.plugin("data", json!({"keep_running": true}));
    p.status("ready", SOON);
    p.shut_down("disabled", false);
    assert!(!computer.is_up());
}

#[test]
fn the_last_install_that_uses_the_server_stops_it() {
    let computer = Computer::new("shared");
    let one = computer.installed(json!({}));
    let two = computer.plugin("other-project", json!({}));
    two.status("ready", SOON);
    one.shut_down("removed", true);
    assert!(computer.is_up());
    two.shut_down("exit", false);
    assert!(!computer.is_up());
}

#[test]
fn a_server_that_keeps_stopping_is_left_alone_until_asked() {
    let computer = Computer::new("crash");
    let mut p = computer.installed(json!({}));
    let crash = computer.shared().join(format!("crash-engine-{VERSION}"));
    std::fs::write(&crash, "").unwrap();
    p.action("restart");
    let status = p.status("error", Duration::from_secs(120));
    assert!(
        status["detail"].as_str().unwrap().contains("boom"),
        "{status}"
    );
    assert_eq!(status["actions"], json!(["restart", "repair"]));
    // A turn is not lost over it.
    assert_eq!(p.call("chat/turn_end", turn(7, "seven")), json!({}));
    std::fs::remove_file(crash).unwrap();
    p.action("restart");
    p.status("ready", SOON);
    computer.holds("pg/saved.log", "User: seven");
}

#[test]
fn a_newer_server_that_does_not_start_gives_the_data_back_to_the_older_one() {
    let computer = Computer::new("update");
    computer.installed(json!({})).shut_down("exit", false);
    // As if an older plugin had installed it.
    let shared = computer.shared();
    let (new, old) = (format!("engine-{VERSION}"), "engine-1.0.0");
    std::fs::rename(shared.join(&new), shared.join(old)).unwrap();
    let mut server = computer.server();
    server["version"] = json!("1.0.0");
    std::fs::write(shared.join("server.json"), server.to_string()).unwrap();
    std::fs::write(shared.join("pg/made-by"), old).unwrap();

    let mut p = computer.plugin("data", json!({}));
    let status = p.status("ready", SOON);
    assert_eq!(status["actions"], json!(["install"]), "{status}");
    std::fs::write(shared.join(format!("crash-{new}")), "").unwrap();
    p.action("install");
    p.status("working", SOON);
    let status = p.status("ready", SOON);
    let detail = status["detail"].as_str().unwrap();
    assert!(
        detail.contains("did not start") && detail.contains("boom"),
        "{detail}"
    );
    assert_eq!(computer.read("pg/made-by"), old);
    assert!(!shared.join(&new).exists());

    std::fs::remove_file(shared.join(format!("crash-{new}"))).unwrap();
    p.action("install");
    p.status("working", SOON);
    p.status("ready", SOON);
    assert_eq!(computer.server()["version"], VERSION);
    assert_eq!(computer.read("pg/made-by"), old);
    assert!(!shared.join(old).exists() && !shared.join("pg.before-1.0.0").exists());
}

#[test]
fn deleting_the_memory_leaves_no_copy_and_the_server_goes_on() {
    let computer = Computer::new("delete");
    let mut p = computer.installed(json!({"model": "claude-code"}));
    p.call("chat/turn_end", turn(1, "secret words"));
    computer.holds("pg/saved.log", "secret words");
    let reply = p.action("test_model");
    let why = reply["error"]["message"].as_str().unwrap();
    assert!(why.contains("sign-in"), "{why}");

    p.action("delete_memory");
    p.status("working", SOON);
    p.status("ready", SOON);
    assert_eq!(computer.read("pg/saved.log"), "");
    assert!(computer.read("pg0-calls.log").contains("drop --force"));
    for folder in ["queue", "chats"] {
        let folder = computer.root.join("data").join(folder);
        for file in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let text = std::fs::read_to_string(file.path()).unwrap();
            assert!(!text.contains("secret words"), "{text}");
        }
    }
}

#[test]
fn an_rma_that_went_without_a_word_leaves_no_server_behind() {
    let computer = Computer::new("eof");
    let p = computer.installed(json!({}));
    p.hang_up();
    assert!(!computer.is_up());
}

#[test]
fn a_model_that_needs_a_key_is_asked_for_it_first() {
    let computer = Computer::new("key");
    let p = computer.plugin("data", json!({"model": "openai"}));
    let status = p.status("needs_setup", SOON);
    assert!(
        status["title"].as_str().unwrap().contains("API key"),
        "{status}"
    );
}
