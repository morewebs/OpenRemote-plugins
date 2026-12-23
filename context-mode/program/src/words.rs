//! RMA's words for a chat's events, put into Context Mode's and back. Context
//! Mode is spoken to as Claude Code speaks to it, whichever App runs the chat:
//! RMA has already made the Apps alike.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::shell::{self, Files};

/// What Context Mode calls its tools in Claude Code.
const ITS_PREFIX: &str = "mcp__plugin_context-mode_context-mode__";
/// Context Mode leaves an output of up to this many bytes as it is.
const LEFT_ALONE: usize = 4096;
/// A file up to this size is read whole. Cut, the agent would ask for the rest.
const WHOLE_FILE: usize = 16384;
/// The same for the output of a read whose file is not found, as Apps may put a
/// number before each line.
const WHOLE_READ: usize = 32768;

/// How Context Mode's refusals begin when a rule in Claude Code's settings is
/// behind them. Its others are advice on keeping large output out. Claude Code
/// applies those rules to its own tools itself, and other Apps have their own.
const RULE_REFUSALS: [&str; 3] = [
    "Blocked by security policy: matches deny pattern",
    "context-mode: your deny rules could not be read",
    "context-mode: could not parse this command; it may be blocked by your own rules",
];
/// Files that tell an agent how to work.
const INSTRUCTION_FILES: [&str; 6] = [
    "skill.md",
    "agents.md",
    "agents.override.md",
    "claude.md",
    "claude.local.md",
    "gemini.md",
];

/// What an agent is told of Context Mode as its conversation begins: the
/// server's own instructions, which an App would show for a server of its own.
const INSTRUCTIONS: &str = "context-mode keeps large output out of the conversation.

When a step counts, sums, filters or finds something in over about 20 lines of data (logs, test or build output, big JSON or CSV, long files, web pages), use ctx_execute and print only the answer, not a raw Bash or Read result.

A large tool result may be indexed and cut to its best-matching parts; ctx_search then finds the rest. A very large file's Read is denied: read a line range, or ctx_execute with file set. Use normal tools for small output and edits.";

pub fn app(params: &Value) -> &str {
    params["chat"]["harness"].as_str().unwrap_or_default()
}

/// The chat's project folder; a chat in none works in the home folder.
pub fn project(params: &Value) -> PathBuf {
    if let Some(folder) = params["chat"]["workspace"].as_str() {
        return PathBuf::from(folder);
    }
    home().unwrap_or_default()
}

pub fn home() -> Option<PathBuf> {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(home).map(PathBuf::from)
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

/// A file in a folder called `skills`, or one of the files above.
fn instruction_path(path: &str) -> bool {
    let path = path.replace('\\', "/").to_lowercase();
    let parts: Vec<&str> = path.split('/').collect();
    let (file, folders) = parts.split_last().expect("split gives one");
    INSTRUCTION_FILES.contains(file)
        || folders.contains(&"skills")
        || (*file == "skills" && !folders.is_empty())
}

/// Whether the call reads an agent's instructions, or is a command that names
/// such a file.
fn instructions(params: &Value) -> bool {
    let input = &params["tool"]["input"];
    match params["tool"]["kind"].as_str() {
        Some("read") => input["path"].as_str().is_some_and(instruction_path),
        Some("shell") => input["command"].as_str().is_some_and(|command| {
            command
                .split(|c: char| c.is_whitespace() || "'\"`;|&()<>=,".contains(c))
                .filter(|word| !word.contains("://"))
                .flat_map(|word| word.split(':'))
                .any(instruction_path)
        }),
        _ => false,
    }
}

/// Whether Context Mode may put other words in this output's place. An App's
/// other tools give the agent instructions, not data: a skill, a tool's
/// arguments, the agent's own list of steps. Those are never cut, and nor is
/// an instruction file that is read like any other, or the part of a file the
/// agent asked for.
pub fn may_change(params: &Value) -> bool {
    let data = ["shell", "read", "search", "fetch", "mcp"];
    let input = &params["tool"]["input"];
    let read = params["tool"]["kind"] == "read";
    let part = !(input["offset"].is_null() && input["limit"].is_null());
    let output = params["output"].as_str().map_or(0, str::len);
    data.contains(&params["tool"]["kind"].as_str().unwrap_or_default())
        && params["can_replace"] == json!(true)
        && params["is_error"] != json!(true)
        && output > LEFT_ALONE
        && !(read && (part || normal_file(params, output)))
        && !instructions(params)
}

/// Whether the file a call reads is small enough to be read whole.
fn normal_file(params: &Value, output: usize) -> bool {
    let path = params["tool"]["input"]["path"].as_str();
    let file = path.and_then(|p| std::fs::metadata(project(params).join(p)).ok());
    match file.filter(|f| f.is_file()) {
        Some(file) => file.len() <= WHOLE_FILE as u64,
        None => output <= WHOLE_READ,
    }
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

/// A call of one of Context Mode's own tools, for its hook to hold against the
/// user's Claude Code rules. None when there is nothing to check: in another
/// App's chat, or for a tool that only handles what is already stored.
pub fn check(params: &Value) -> Option<Value> {
    let name = params["name"].as_str()?;
    let stored = ["ctx_search", "ctx_stats", "ctx_resume", "ctx_purge"];
    if app(params) != "claude" || stored.contains(&name) {
        return None;
    }
    Some(json!({
        "session_id": params["chat"]["id"],
        "cwd": project(params),
        "rma_claude": true,
        "hook_event_name": "PreToolUse",
        "tool_name": format!("{ITS_PREFIX}{name}"),
        "tool_input": params["arguments"],
    }))
}

/// The files a checked call names, and those its shell commands do.
pub fn files(params: &Value, root: &Path) -> Files {
    let arguments = &params["arguments"];
    let shells = ["shell", "sh", "bash", "zsh", "dash", "ksh", "fish"];
    let commands: Vec<&str> = match params["name"].as_str() {
        Some("ctx_execute") => {
            let language = arguments["language"].as_str().unwrap_or_default();
            let language = language.to_lowercase();
            let name = language.rsplit(['/', '\\']).next().unwrap_or_default();
            let shell = shells.contains(&name.strip_suffix(".exe").unwrap_or(name));
            arguments["code"]
                .as_str()
                .filter(|_| shell)
                .into_iter()
                .collect()
        }
        Some("ctx_batch") => {
            let commands = arguments["commands"].as_array().into_iter().flatten();
            commands.filter_map(Value::as_str).collect()
        }
        _ => Vec::new(),
    };
    let mut files = Files::default();
    for file in ["file", "path"]
        .iter()
        .filter_map(|f| arguments[f].as_str())
    {
        let file = root.join(file).to_string_lossy().into_owned();
        files.read.push(file);
    }
    for command in commands {
        shell::files(command, root, &mut files);
    }
    files
}

/// Why a checked call may not run, or None when it may.
pub fn refusal(params: &Value, said: &Value) -> Option<String> {
    let said = &said["hookSpecificOutput"];
    let why = said["permissionDecisionReason"]
        .as_str()
        .unwrap_or("Context Mode refused the call");
    let why = rename(why, app(params));
    match said["permissionDecision"].as_str()? {
        "deny" => Some(why),
        "ask" => Some(format!(
            "{why}\nThe user has to be asked first: do this with your own shell, read or fetch tool, which can ask them."
        )),
        _ => None,
    }
}

/// The call of `ctx_execute` that a refused call is sent to, where a rule of
/// the user's may cover it.
pub fn advised(params: &Value, answer: &Value) -> Option<Value> {
    if app(params) != "claude" || answer["deny"].is_null() {
        return None;
    }
    let input = &params["tool"]["input"];
    let arguments = match params["tool"]["kind"].as_str()? {
        "shell" => json!({"language": "shell", "code": input["command"]}),
        "read" => json!({"language": "javascript", "code": "", "file": input["path"]}),
        _ => return None,
    };
    Some(json!({"name": "ctx_execute", "arguments": arguments, "chat": params["chat"]}))
}

/// Whether a refusal of one of the App's own tools holds: only advice on size
/// does, and not for an agent's instructions.
fn holds(why: &str, params: &Value) -> bool {
    !RULE_REFUSALS.iter().any(|r| why.starts_with(r)) && !instructions(params)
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
            let why = &said["permissionDecisionReason"];
            text(why)
                .filter(|_| why.as_str().is_some_and(|why| holds(why, params)))
                .map_or(json!({}), |why| json!({"deny": why}))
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
    fn its_own_tools_are_checked_in_claude_code() {
        let mut call = json!({"name": "ctx_batch", "arguments": {"commands": ["ls"]},
            "chat": {"id": "c", "workspace": "/w", "harness": "claude"}});
        let asked = check(&call).unwrap();
        assert_eq!(asked["tool_name"], format!("{ITS_PREFIX}ctx_batch"));
        assert_eq!(asked["tool_input"], call["arguments"]);
        let said = |decision: &str| {
            json!({"hookSpecificOutput": {"permissionDecision": decision,
                "permissionDecisionReason": format!("See {ITS_PREFIX}ctx_search")}})
        };
        let why = refusal(&call, &said("deny")).unwrap();
        assert_eq!(why, "See mcp__openremote__context-mode__ctx_search");
        assert!(refusal(&call, &said("ask"))
            .unwrap()
            .contains("your own shell"));
        assert!(refusal(&call, &said("allow")).is_none());
        assert!(refusal(&call, &Value::Null).is_none());
        call["name"] = json!("ctx_search");
        assert!(check(&call).is_none());
        call["name"] = json!("ctx_batch");
        call["chat"]["harness"] = json!("codex");
        assert!(check(&call).is_none());
    }

    #[test]
    fn the_files_a_call_names_are_found() {
        let named = |name: &str, arguments: Value| {
            let found = files(
                &json!({"name": name, "arguments": arguments}),
                Path::new("/w"),
            );
            (found.read.len(), found.written.len())
        };
        let code = |language: &str| json!({"language": language, "code": "cat a b > c"});
        for shell in ["shell", "bash", "/bin/sh", "C:\\Git\\bash.exe"] {
            assert_eq!(named("ctx_execute", code(shell)), (2, 1));
        }
        assert_eq!(named("ctx_execute", code("python")), (0, 0));
        let file = json!({"language": "python", "code": "x", "file": "a"});
        assert_eq!(named("ctx_execute", file), (1, 0));
        assert_eq!(named("ctx_index", json!({"path": "a"})), (1, 0));
        let batch = json!({"commands": ["cat a", "head a b"], "queries": ["q"]});
        assert_eq!(named("ctx_batch", batch), (2, 0));
    }

    #[test]
    fn a_read_of_a_part_or_a_normal_file_stays_whole() {
        let text = |bytes: usize| "a line\n".repeat(bytes / 7);
        assert!(!may_change(&end("read", "Read", &text(32_768))));
        assert!(may_change(&end("shell", "Bash", &text(16_384))));
        let mut read = end("read", "Read", &text(33_000));
        assert!(may_change(&read));
        read["tool"]["input"]["offset"] = Value::Null;
        assert!(may_change(&read));
        read["tool"]["input"]["limit"] = json!(900);
        assert!(!may_change(&read));
    }

    #[test]
    fn a_file_is_normal_by_its_own_size() {
        let folder = std::env::temp_dir().join(format!("ctx-size-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut read = end("read", "read", &"1: a line\n".repeat(4_000));
        read["chat"]["workspace"] = json!(folder);
        for (bytes, cut) in [(16_384, false), (16_385, true)] {
            std::fs::write(folder.join("a.txt"), "x".repeat(bytes)).unwrap();
            assert_eq!(may_change(&read), cut, "{bytes}");
        }
        std::fs::remove_dir_all(folder).unwrap();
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
    fn skills_and_instruction_files_stay_whole() {
        let long = "a line\n".repeat(5_000);
        let call = |kind: &str, field: &str, value: &str| {
            let mut call = end(kind, "some_tool", &long);
            call["tool"]["input"] = json!({field: value});
            call
        };
        let refused = |reason: &str| {
            json!({"hookSpecificOutput": {"permissionDecision": "deny",
                "permissionDecisionReason": reason}})
        };
        for path in [
            "/home/me/.codex/skills/pdf/SKILL.md",
            "/home/me/.grok/skills/pdf/forms.md",
            "/home/me/.config/opencode/skills/pdf/forms.md",
            "/home/me/.pi/agent/skills/pdf/forms.md",
            "C:\\Users\\me\\.agents\\Skills\\pdf\\forms.md",
            "skill.md",
            "docs/AGENTS.md",
            "D:\\work\\claude.md",
        ] {
            for call in [
                call("read", "path", path),
                call("shell", "command", &format!("cat '{path}' | head -400")),
            ] {
                assert!(!may_change(&call), "{path}");
                let large = reply("chat/tool_start", &call, Some(&refused("Read it in parts")));
                assert_eq!(large, json!({}), "{path}");
            }
        }
        assert!(may_change(&call("read", "path", "src/skills.log")));
        for command in ["npm test", "grep skills a.log", "curl https://a.b/skills/c"] {
            assert!(may_change(&call("shell", "command", command)), "{command}");
        }
    }

    #[test]
    fn claude_codes_rules_do_not_stop_an_apps_own_tools() {
        let mut call = end("shell", "Bash", "");
        for reason in RULE_REFUSALS {
            let said = json!({"hookSpecificOutput": {"permissionDecision": "deny",
                "permissionDecisionReason": format!("{reason} Bash(npm *)")}});
            for app in ["claude", "codex", "grok", "opencode", "pi"] {
                call["chat"]["harness"] = json!(app);
                assert_eq!(reply("chat/tool_start", &call, Some(&said)), json!({}));
            }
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
