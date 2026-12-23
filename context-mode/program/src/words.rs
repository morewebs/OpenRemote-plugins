//! RMA's words for a chat's events, put into Context Mode's and back. Context
//! Mode is spoken to as Claude Code speaks to it, whichever App runs the chat:
//! RMA has already made the Apps alike.

use std::path::PathBuf;

use serde_json::{json, Map, Value};

/// What Context Mode calls its tools in Claude Code.
const ITS_PREFIX: &str = "mcp__plugin_context-mode_context-mode__";
/// Context Mode leaves an output of up to this many bytes as it is.
const LEFT_ALONE: usize = 4096;

/// What an agent is told of Context Mode as its conversation begins: the
/// server's own instructions, which an App would show for a server of its own.
const INSTRUCTIONS: &str = "context-mode keeps large output out of the conversation.

When a step counts, sums, filters or finds something in over about 20 lines of data (logs, test or build output, big JSON or CSV, long files, web pages), use ctx_execute and print only the answer, not a raw Bash or Read result.

A large tool result is indexed and cut to its best-matching parts; ctx_search finds the rest. A large file's Read is denied: read a line range, or ctx_execute with file set. Use normal tools for small output and edits.";

pub fn app(params: &Value) -> &str {
    params["chat"]["harness"].as_str().unwrap_or_default()
}

/// The chat's project folder; a chat in none works in the home folder.
pub fn project(params: &Value) -> PathBuf {
    if let Some(folder) = params["chat"]["workspace"].as_str() {
        return PathBuf::from(folder);
    }
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(home)
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Which of Context Mode's own tools a name is, in any App's spelling.
fn own_tool(name: &str) -> Option<&str> {
    ["context-mode__", "context_mode__", "context-mode-"]
        .iter()
        .find_map(|p| name.split_once(p))
        .map(|(_, tool)| tool)
        .filter(|tool| tool.starts_with("ctx_"))
}

/// The call as Claude Code would name it.
fn tool(params: &Value) -> Option<(String, Value)> {
    let tool = &params["tool"];
    let name = tool["name"].as_str()?;
    // RMA's own tools answer short, and their words are not a file's.
    if own_tool(name).is_some() || name.contains("openremote__") {
        return None;
    }
    let mut input: Map<String, Value> = tool["input"].as_object().cloned().unwrap_or_default();
    let named = match tool["kind"].as_str().unwrap_or_default() {
        "shell" => "Bash",
        "read" => {
            if let Some(path) = input.get("path").cloned() {
                input.insert("file_path".into(), path);
            }
            "Read"
        }
        "edit" => {
            if let Some(path) = input.get("path").cloned() {
                input.insert("file_path".into(), path);
            }
            "Edit"
        }
        "search" => "Grep",
        "fetch" => "WebFetch",
        _ => name,
    };
    Some((named.to_string(), Value::Object(input)))
}

/// Whether Context Mode may put other words in this output's place. An App's
/// other tools give the agent instructions, not data: a skill, a tool's
/// arguments, the agent's own list of steps. Those are never cut.
pub fn may_change(params: &Value) -> bool {
    let data = ["shell", "read", "search", "fetch", "mcp"];
    data.contains(&params["tool"]["kind"].as_str().unwrap_or_default())
        && params["can_replace"] == json!(true)
        && params["is_error"] != json!(true)
        && params["output"].as_str().map_or(0, str::len) > LEFT_ALONE
}

/// The event as Context Mode's hook reads it, or None when it is not for it.
pub fn payload(method: &str, params: &Value) -> Option<Value> {
    let mut event = json!({
        "session_id": params["chat"]["id"],
        "cwd": project(params),
        "rma_claude": app(params) == "claude",
    });
    match method {
        "chat/session_start" => {
            // A conversation that has just begun has nothing to pick up.
            let source = params["source"].as_str()?;
            if source != "compact" && source != "resume" {
                return None;
            }
            event["hook_event_name"] = json!("SessionStart");
            event["source"] = json!(source);
        }
        "chat/turn_start" => {
            event["hook_event_name"] = json!("UserPromptSubmit");
            event["prompt"] = params["text"].clone();
        }
        "chat/tool_start" | "chat/tool_end" => {
            let (name, input) = tool(params)?;
            if let Some(agent) = params["tool"].get("agent") {
                event["agent_id"] = agent["id"].clone();
                event["agent_type"] = agent["type"].clone();
            }
            event["tool_use_id"] = params["call"].clone();
            event["tool_input"] = input;
            if method == "chat/tool_start" {
                event["hook_event_name"] = json!("PreToolUse");
            } else {
                let output = params["output"].as_str()?;
                event["hook_event_name"] = json!("PostToolUse");
                event["tool_response"] = if name == "Bash" {
                    json!({"stdout": output, "stderr": "", "interrupted": false,
                           "is_error": params["is_error"]})
                } else {
                    json!([{"type": "text", "text": output}])
                };
            }
            event["tool_name"] = json!(name);
        }
        _ => return None,
    }
    Some(event)
}

/// The hook's answer as RMA reads one.
pub fn reply(method: &str, params: &Value, said: Option<&Value>) -> Value {
    let said = said.map_or(&Value::Null, |s| &s["hookSpecificOutput"]);
    let text = |v: &Value| v.as_str().map(|s| rename(s, app(params)));
    match method {
        "chat/session_start" => {
            let mut context = format!("{INSTRUCTIONS}{}", way_in(app(params)));
            if let Some(more) = text(&said["additionalContext"]) {
                context = format!("{context}\n\n{more}");
            }
            json!({"context": context})
        }
        "chat/turn_start" => text(&said["additionalContext"])
            .map_or(json!({}), |context| json!({"context": context})),
        "chat/tool_start" if said["permissionDecision"] == "deny" => {
            text(&said["permissionDecisionReason"]).map_or(json!({}), |why| json!({"deny": why}))
        }
        "chat/tool_end" => {
            let new = &said["updatedToolOutput"];
            let new = if new.is_array() {
                &new[0]["text"]
            } else {
                &new["stdout"]
            };
            text(new).map_or(json!({}), |output| json!({"output": output}))
        }
        _ => json!({}),
    }
}

/// A tool's result with the names in its texts as the agent knows them.
pub fn named(result: &Value, app: &str) -> Value {
    let mut result = result.clone();
    if let Some(blocks) = result["content"].as_array_mut() {
        for block in blocks {
            if let Some(text) = block["text"].as_str() {
                block["text"] = json!(rename(text, app));
            }
        }
    }
    result
}

/// How an App spells the plugin's tools to its agent, up to the tool's name.
fn prefix(app: &str) -> &'static str {
    match app {
        // Pi and Codex know no `-` in a name.
        "codex" | "pi" => "mcp__openremote__context_mode__",
        // These two reach the tools through one of their own.
        "grok" => "openremote__context-mode-",
        "opencode" => "context-mode__",
        _ => "mcp__openremote__context-mode__",
    }
}

/// How the agent calls the tools, where the App does not list them as its own.
fn way_in(app: &str) -> &'static str {
    match app {
        "grok" => {
            "\n\nCall these with use_tool, as openremote__context-mode-ctx_execute and so on. search_tool gives their arguments."
        }
        "opencode" => {
            "\n\nIf these are not in your tool list, call them inside execute, as tools.openremote[\"context-mode__ctx_execute\"] and so on. search(\"ctx_\") there gives their arguments."
        }
        _ => "",
    }
}

fn rename(text: &str, app: &str) -> String {
    // The same search as a shell command, for an agent without the tools.
    // Every chat RMA asks about has them.
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| match line.find(" Or run: node ") {
            Some(at) if line.contains("ctx_search(") => &line[..at],
            _ => line,
        })
        .collect();
    lines.join("\n").replace(ITS_PREFIX, prefix(app))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(kind: &str, name: &str, output: &str) -> Value {
        json!({"chat": {"id": "c", "workspace": "/w", "harness": "codex"}, "call": "1",
               "tool": {"name": name, "kind": kind, "input": {"path": "a.txt"}},
               "output": output, "is_error": false, "can_replace": true})
    }

    #[test]
    fn every_apps_shell_and_read_are_claude_codes() {
        let shell = payload("chat/tool_end", &end("shell", "exec_command", "x")).unwrap();
        assert_eq!(shell["tool_name"], "Bash");
        assert_eq!(shell["tool_response"]["stdout"], "x");
        let read = payload("chat/tool_end", &end("read", "read_file", "x")).unwrap();
        assert_eq!(read["tool_name"], "Read");
        assert_eq!(read["tool_input"]["file_path"], "a.txt");
        assert_eq!(read["tool_response"][0]["text"], "x");
    }

    #[test]
    fn its_own_tools_and_rmas_are_left_alone() {
        for name in [
            "mcp__openremote__context-mode__ctx_search",
            "openremote_context-mode__ctx_search",
            "mcp__openremote__context-mode-ctx_search",
            "mcp__openremote__read_chat",
        ] {
            assert!(payload("chat/tool_start", &end("mcp", name, "")).is_none());
        }
        assert!(payload("chat/tool_start", &end("mcp", "mcp__github__list", "")).is_some());
    }

    #[test]
    fn answers_name_the_tools_as_the_agent_knows_them() {
        let said = json!({"hookSpecificOutput": {"updatedToolOutput": [{"type": "text", "text":
            "Cut. Call mcp__plugin_context-mode_context-mode__ctx_search({source:\"s1\"}) Or run: node 'x' s1"}]}});
        let reply = reply("chat/tool_end", &end("read", "read", ""), Some(&said));
        assert_eq!(
            reply["output"],
            "Cut. Call mcp__openremote__context_mode__ctx_search({source:\"s1\"})"
        );
    }

    #[test]
    fn instructions_for_the_agent_are_never_cut() {
        let long = "a line\n".repeat(2_000);
        assert!(may_change(&end("shell", "Bash", &long)));
        assert!(may_change(&end("mcp", "mcp__github__list", &long)));
        for name in ["search_tool", "execute", "ToolSearch", "Skill"] {
            assert!(!may_change(&end("other", name, &long)), "{name}");
        }
    }

    #[test]
    fn a_question_for_the_user_is_the_apps_own_to_ask() {
        let said = json!({"hookSpecificOutput": {"permissionDecision": "ask",
            "permissionDecisionReason": "a rule"}});
        let asked = reply("chat/tool_start", &end("shell", "Bash", ""), Some(&said));
        assert_eq!(asked, json!({}));
    }

    #[test]
    fn a_new_conversation_is_told_how_and_not_to_look_back() {
        let params = json!({"chat": {"id": "c", "harness": "claude"}, "source": "startup"});
        assert!(payload("chat/session_start", &params).is_none());
        let reply = reply("chat/session_start", &params, None);
        assert!(reply["context"].as_str().unwrap().contains("ctx_execute"));
    }
}
