//! What the plugin asks RMA for, read from its own openremote.json and the
//! catalog.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn read(path: &str) -> Value {
    serde_json::from_slice(&std::fs::read(folder().join(path)).unwrap()).unwrap()
}

#[test]
fn it_declares_its_hooks_tools_and_powers() {
    let m = read("openremote.json");
    assert_eq!(
        m["powers"],
        json!(["run_programs", "read_chats", "agent_tools", "network"])
    );
    assert_eq!(m["runtime"], "process");
    assert_eq!(
        m["requires"],
        json!(["turn_hooks", "chat_deleted", "turn_kinds", "plugin_setup"])
    );
    assert_eq!(m["entry"]["command"], "bin/hindsight-plugin");
    assert_eq!(
        m["entry"]["linux"]["command"],
        "bin/linux-x64/hindsight-plugin"
    );
    assert_eq!(m["entry"]["macos"]["command"], "bin/macos/hindsight-plugin");
    assert_eq!(
        m["contributes"]["hooks"],
        json!([
            "turn_start",
            "turn_end",
            "turn_command",
            "turn_steer",
            "turn_answer",
            "chat_deleted",
            "chat_rewound"
        ])
    );
    assert_eq!(m["contributes"]["start"], "boot");
    let tools = m["contributes"]["tools"].as_array().unwrap();
    let named: Vec<(&str, bool)> = tools
        .iter()
        .map(|t| (t["name"].as_str().unwrap(), t["read_only"] == json!(true)))
        .collect();
    assert_eq!(
        named,
        [("recall", true), ("reflect", true), ("remember", false)]
    );
    let secrets: Vec<&Value> = m["contributes"]["settings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["type"] == "secret")
        .map(|s| &s["key"])
        .collect();
    assert_eq!(secrets, ["api_key", "model_key"]);
}

#[test]
fn the_user_chooses_the_server_and_what_is_dangerous_asks_first() {
    let m = read("openremote.json");
    let settings = m["contributes"]["settings"].as_array().unwrap();
    let server = settings.iter().find(|s| s["key"] == "server").unwrap();
    // With a default, a large server could be installed for somebody who
    // never chose one.
    assert!(server.get("default").is_none());
    let address = settings.iter().find(|s| s["key"] == "server_url").unwrap();
    assert!(address.get("default").is_none());
    let actions = m["contributes"]["actions"].as_array().unwrap();
    assert!(actions.len() <= 8);
    for action in actions {
        assert_eq!(action["show_when"]["key"], "server");
        let id = action["id"].as_str().unwrap();
        let asks = ["install", "repair", "delete_memory"].contains(&id);
        assert_eq!(action["confirm"].is_string(), asks, "{id}");
        assert_eq!(action["danger"] == json!(true), id == "delete_memory");
    }
}

#[test]
fn it_is_not_listed_yet_and_windows_has_its_build() {
    let m = read("openremote.json");
    // Unlisted until a stable RMA has turn hooks: older ones cannot install it.
    let catalog = read("../.claude-plugin/marketplace.json");
    let listed = catalog["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["name"] == "hindsight");
    assert!(!listed, "list it with the release that has turn hooks");
    assert_eq!(read(".claude-plugin/plugin.json")["version"], m["version"]);
    let exe = m["entry"]["windows"]["command"].as_str().unwrap();
    assert!(
        folder().join(exe).is_file(),
        "{exe} is committed (built by the Binaries workflow)"
    );
}
