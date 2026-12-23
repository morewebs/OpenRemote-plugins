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
    assert_eq!(m["requires"], json!(["turn_hooks"]));
    assert_eq!(m["entry"]["command"], "bin/hindsight-plugin");
    assert_eq!(
        m["entry"]["linux"]["command"],
        "bin/linux-x64/hindsight-plugin"
    );
    assert_eq!(m["entry"]["macos"]["command"], "bin/macos/hindsight-plugin");
    assert_eq!(m["contributes"]["hooks"], json!(["turn_start", "turn_end"]));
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
        .collect();
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0]["key"], "api_key");
}

#[test]
fn the_catalog_agrees_and_windows_has_its_build() {
    let m = read("openremote.json");
    let catalog = read("../.claude-plugin/marketplace.json");
    let entry = catalog["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "hindsight")
        .expect("in the catalog");
    assert_eq!(entry["source"], "./hindsight");
    assert_eq!(entry["version"], m["version"]);
    assert_eq!(read(".claude-plugin/plugin.json")["version"], m["version"]);
    assert_eq!(entry["metadata"]["openremote"]["powers"], m["powers"]);
    assert_eq!(entry["metadata"]["openremote"]["requires"], m["requires"]);
    let exe = m["entry"]["windows"]["command"].as_str().unwrap();
    assert!(
        folder().join(exe).is_file(),
        "{exe} is committed (built by the Binaries workflow)"
    );
}
