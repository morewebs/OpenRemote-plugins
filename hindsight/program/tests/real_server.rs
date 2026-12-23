//! The real thing, without a language model: downloads about 1.5 GB, so it is
//! run by a workflow of its own (.github/workflows/hindsight-server.yml).

mod common;

use std::time::{Duration, Instant};

use common::Plugin;
use serde_json::{json, Value};

const LONG: Duration = Duration::from_secs(30 * 60);

/// Asks until the server has worked through what was saved.
fn recalled(p: &mut Plugin, chat: &Value) {
    let until = Instant::now() + Duration::from_secs(180);
    loop {
        let (_, text) = p.tool(
            "recall",
            json!({"query": "Which database do we use?"}),
            chat,
        );
        if text.contains("Postgres on port 5433") {
            return;
        }
        assert!(Instant::now() < until, "{text}");
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[test]
#[ignore = "downloads and runs a real server"]
fn a_real_server_is_installed_remembers_and_goes() {
    let root = std::env::temp_dir().join(format!("hsr-{}", std::process::id()));
    let (data, shared) = (root.join("data"), root.join("shared"));
    let pg0 = std::env::home_dir().unwrap().join(".pg0");
    assert!(!pg0.exists(), "this test wants a computer without pg0");
    let start = || {
        let settings = json!({"server": "local", "bank": "one"});
        let plugin = json!({"data": data, "shared_data": shared});
        Plugin::start_with(settings, plugin, &[])
    };
    let chat = json!({"id": "c1", "workspace": null});

    let mut p = start();
    p.status("needs_setup", LONG);
    p.action("install");
    p.status("ready", LONG);
    p.call(
        "chat/turn_end",
        json!({"chat": chat, "turn": 1, "outcome": "completed", "origin": null,
            "user": "We use Postgres on port 5433.", "assistant": "Noted.",
            "event": {"id": "0b0f3c1e-5b0e-4f5e-9a53-000000000001", "at": 1_766_500_000_000_u64, "attempt": 1}}),
    );
    recalled(&mut p, &chat);
    let began = Instant::now();
    p.shut_down("exit", false);
    assert!(began.elapsed() < Duration::from_secs(5));

    // Its entry in ~/.pg0 goes with a removal, the data only when RMA deletes
    // the folder: another install must still find it.
    let p = start();
    p.status("ready", LONG);
    p.shut_down("removed", true);
    assert!(!pg0.exists());
    let mut p = start();
    p.status("ready", LONG);
    recalled(&mut p, &chat);
    p.shut_down("removed", true);
    std::fs::remove_dir_all(root).expect("nothing still runs from the folder");
}
