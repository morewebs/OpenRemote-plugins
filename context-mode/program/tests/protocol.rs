//! The program as RMA runs it, with Context Mode's real engine. Needs Node
//! 24.15 or later, which Context Mode itself runs on.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

struct Plugin {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    folder: PathBuf,
    app: &'static str,
}

impl Plugin {
    fn start(name: &str) -> Self {
        Self::start_with(name, |_, _| {})
    }

    fn start_with(name: &str, change: impl Fn(&mut Command, &Path)) -> Self {
        let folder = std::env::temp_dir().join(format!("ctx-{name}-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("project")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_context-mode-plugin"));
        command
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))
            .env("OPENREMOTE_PLUGIN_DATA", folder.join("data"))
            .env("CLAUDE_CONFIG_DIR", folder.join("claude"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        change(&mut command, &folder);
        let mut child = command.spawn().unwrap();
        let mut plugin = Self {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            folder,
            app: "codex",
        };
        assert_eq!(plugin.ask("initialize", json!({}))["protocol"], 1);
        plugin
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        self.answer()
    }

    fn answer(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].take()
    }

    fn chat(&self) -> Value {
        json!({"id": "chat-1", "workspace": self.folder.join("project"), "harness": self.app})
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let chat = self.chat();
        let params = json!({"name": name, "arguments": arguments, "chat": chat});
        self.ask("tools/call", params)
    }

    fn tool(&mut self, name: &str, arguments: Value) -> String {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], false, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    fn refused(&mut self, name: &str, arguments: Value) -> String {
        let result = self.call(name, arguments);
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }

    fn before(&mut self, kind: &str, input: Value) -> Value {
        let chat = self.chat();
        let tool = json!({"name": "some_tool", "kind": kind, "input": input});
        self.ask(
            "chat/tool_start",
            json!({"chat": chat, "turn": 0, "call": "c1", "tool": tool}),
        )
    }

    /// Claude Code settings, in the user's folder or the project's `.claude`.
    fn rules(&self, folder: &str, permissions: Value) {
        let folder = self.folder.join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let settings = json!({"permissions": permissions}).to_string();
        std::fs::write(folder.join("settings.json"), settings).unwrap();
    }

    fn after(&mut self, kind: &str, input: Value, output: &str) -> Value {
        let chat = self.chat();
        let tool = json!({"name": "some_tool", "kind": kind, "input": input});
        self.ask(
            "chat/tool_end",
            json!({"chat": chat, "turn": 0, "call": "c1", "tool": tool, "output": output,
                   "is_error": false, "can_replace": true}),
        )
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn long_log() -> String {
    let mut log: String = (0..900).map(|i| format!("ok {i} - passes\n")).collect();
    log.push_str("FAIL the parser drops the last row\n");
    log
}

#[test]
fn a_long_output_is_cut_and_the_rest_can_be_found() {
    let mut plugin = Plugin::start("long");
    // The tool waits for Node to be found, so the hook after it has one.
    assert_eq!(
        plugin
            .tool(
                "ctx_execute",
                json!({"language": "javascript", "code": "console.log(6 * 7)"})
            )
            .trim(),
        "42"
    );
    let log = long_log();
    let reply = plugin.after("shell", json!({"command": "npm test"}), &log);
    let left = reply["output"].as_str().expect("a shorter output");
    assert!(left.len() < 600, "{left}");
    assert!(left.contains("FAIL the parser"), "{left}");
    assert!(
        left.contains("mcp__openremote__context_mode__ctx_search"),
        "{left}"
    );
    assert!(!left.contains("search.mjs"), "{left}");
    let found = plugin.tool("ctx_search", json!({"queries": ["ok 512"]}));
    assert!(found.contains("ok 512"), "{found}");

    // A web page is cut like it, as its fetch is never refused.
    let page = json!({"url": "http://127.0.0.1:9/"});
    assert_eq!(plugin.before("fetch", page.clone()), json!({}));
    let reply = plugin.after("fetch", page, &log.replace("passes", "is a line"));
    assert!(reply["output"].as_str().expect("a cut page").len() < 6_000);

    // A short one stays whole.
    let short = plugin.after("shell", json!({"command": "ls"}), "a.txt");
    assert_eq!(short, json!({}));
}

#[test]
fn a_big_file_is_not_read_whole_and_a_compacted_chat_is_reminded() {
    let mut plugin = Plugin::start("big");
    plugin.tool("ctx_stats", json!({}));
    let file = plugin.folder.join("project").join("big.log");
    std::fs::write(&file, long_log().repeat(12)).unwrap();
    let chat = plugin.chat();
    let read = |input: Value| {
        json!({"chat": chat, "turn": 0, "call": "c1",
               "tool": {"name": "read_file", "kind": "read", "input": input}})
    };
    // A normal source file, and a part of any file, stay as they are.
    let source = "    let next = 1;\n".repeat(900);
    assert!(source.len() < 16_384);
    std::fs::write(plugin.folder.join("project/a.rs"), &source).unwrap();
    let lines = source.lines().enumerate();
    let numbered: String = lines.map(|(i, l)| format!("{}: {l}\n", i + 1)).collect();
    assert!(numbered.len() > 16_384);
    let normal = json!({"path": "a.rs"});
    assert_eq!(plugin.before("read", normal.clone()), json!({}));
    assert_eq!(plugin.after("read", normal, &numbered), json!({}));
    let part = json!({"path": file, "offset": 1, "limit": 900});
    assert_eq!(plugin.after("read", part, &long_log().repeat(2)), json!({}));

    let whole = plugin.ask("chat/tool_start", read(json!({"path": file})));
    let why = whole["deny"].as_str().expect("a reason");
    assert!(
        why.contains("mcp__openremote__context_mode__ctx_execute"),
        "{why}"
    );
    let some = json!({"path": file, "offset": 1, "limit": 20});
    assert_eq!(plugin.ask("chat/tool_start", read(some)), json!({}));

    let said = plugin.ask(
        "chat/turn_start",
        json!({"chat": chat, "turn": 0, "text": "fix the parser", "origin": null}),
    );
    assert!(said.is_object());
    let start = Instant::now();
    loop {
        let back = plugin.ask(
            "chat/session_start",
            json!({"chat": chat, "source": "compact"}),
        );
        let context = back["context"].as_str().unwrap();
        assert!(context.contains("ctx_execute"), "{context}");
        // The message is written down after its answer.
        if context.contains("fix the parser") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{context}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn a_new_chat_is_told_about_the_tools() {
    let mut plugin = Plugin::start("new");
    // RMA asks this first, while the plugin still looks for Node.
    let chat = plugin.chat();
    let said = plugin.ask(
        "chat/session_start",
        json!({"chat": chat, "source": "startup"}),
    );
    let context = said["context"].as_str().unwrap_or_default();
    assert!(context.contains("ctx_execute"), "{said}");
}

#[test]
fn the_users_claude_code_rules_hold_for_its_tools() {
    let mut plugin = Plugin::start("rules");
    let rules = json!({"deny": ["Bash(echo SECRET*)", "Read(./.env)"], "ask": ["Bash(echo ASK*)"]});
    plugin.rules("claude", rules);
    std::fs::write(plugin.folder.join("project/.env"), "KEY=hidden").unwrap();
    let shell = |code: &str| json!({"language": "shell", "code": code});
    let print = "console.log(require('fs').readFileSync(process.env.CTX_FILE, 'utf8'))";
    let file = json!({"language": "javascript", "code": print, "file": ".env"});
    let batch = json!({"commands": ["echo SECRET hi"], "queries": ["hi"]});

    plugin.app = "claude";
    for (name, arguments) in [
        ("ctx_execute", shell("echo SECRET hi")),
        ("ctx_execute", file),
        ("ctx_batch", batch.clone()),
    ] {
        let why = plugin.refused(name, arguments);
        assert!(why.contains("matches deny pattern"), "{why}");
    }
    let why = plugin.refused("ctx_execute", shell("echo ASK me"));
    assert!(why.contains("your own shell"), "{why}");
    assert!(plugin
        .tool("ctx_execute", shell("echo fine"))
        .contains("fine"));

    // Not the rules of other Apps' chats.
    plugin.app = "codex";
    plugin.tool("ctx_batch", batch);
}

#[test]
fn a_page_the_users_rules_cover_is_not_fetched() {
    let mut plugin = Plugin::start("pages");
    plugin.tool("ctx_stats", json!({}));
    // No page is there, so one that is asked for fails in another way.
    let gone = json!({"url": "http://127.0.0.1:9/"});
    plugin.app = "claude";
    for (deny, url) in [
        ("WebFetch", "http://127.0.0.1:9/"),
        ("WebFetch(domain:127.0.0.1)", "http://127.0.0.1:9/"),
        (
            "WebFetch(domain:*.example.com)",
            "https:\\\\user@API.ex%61mple.com:1/x",
        ),
    ] {
        plugin.rules("claude", json!({"deny": [deny]}));
        let why = plugin.refused("ctx_index", json!({"url": url}));
        assert!(
            why.contains(&format!("matches deny pattern {deny}")),
            "{why}"
        );
    }
    plugin.rules("claude", json!({"deny": ["WebFetch(domain:example.com)"]}));
    let why = plugin.refused("ctx_index", gone.clone());
    assert!(!why.contains("pattern"), "{why}");
    // The App applies its rules to its own fetch.
    assert_eq!(plugin.before("fetch", gone.clone()), json!({}));
    plugin.rules("project/.claude", json!({"ask": ["WebFetch"]}));
    let why = plugin.refused("ctx_index", gone.clone());
    assert!(why.contains("asked first"), "{why}");
    plugin.app = "codex";
    let why = plugin.refused("ctx_index", gone);
    assert!(!why.contains("asked first"), "{why}");
}

#[test]
fn a_command_does_not_print_a_file_the_users_rules_cover() {
    let mut plugin = Plugin::start("files");
    let rules = json!({"deny": ["Read(./.env)"], "ask": ["Read(*.key)"]});
    plugin.rules("claude", rules);
    let project = plugin.folder.join("project");
    std::fs::create_dir_all(project.join("sub")).unwrap();
    for file in [".env", "sub/.env", "a.key"] {
        std::fs::write(project.join(file), "KEY=hidden").unwrap();
    }
    // Its size is no reason to refuse it.
    std::fs::write(project.join("big.log"), long_log().repeat(12)).unwrap();
    let shell = |code: &str| json!({"language": "shell", "code": code});
    let batch = |command: &str| json!({"commands": ["echo hi", command], "queries": ["KEY"]});

    plugin.app = "claude";
    for (command, says) in [
        ("cat big.log .env", "matches deny pattern Read(./.env)"),
        ("wc -c < .env", "matches deny pattern Read(./.env)"),
        ("head -n 1 a.key", "asked first"),
        (
            "cat <<EOF\n$(cat .env)\nEOF",
            "matches deny pattern Read(./.env)",
        ),
    ] {
        for (name, arguments) in [
            ("ctx_execute", shell(command)),
            ("ctx_batch", batch(command)),
        ] {
            let why = plugin.refused(name, arguments);
            assert!(why.contains(says), "{command}: {why}");
        }
    }
    plugin.tool("ctx_execute", shell("cat big.log | tail -n 1"));
    plugin.tool("ctx_execute", shell("cd sub && cat .env"));
    plugin.tool("ctx_execute", shell("ls .env a.key"));
    plugin.rules("claude", json!({"deny": ["Read"]}));
    plugin.refused("ctx_execute", shell("cat big.log"));
    plugin.tool("ctx_execute", shell("ls"));
    plugin.app = "codex";
    plugin.tool("ctx_execute", shell("cat .env"));
}

#[test]
fn nothing_runs_when_a_settings_file_cannot_be_read() {
    let mut plugin = Plugin::start("broken");
    let run = json!({"language": "shell", "code": "echo RAN"});
    // No settings at all are no rules.
    plugin.app = "claude";
    plugin.tool("ctx_execute", run.clone());
    plugin.rules("project/.claude", json!({"deny": []}));
    plugin.rules("claude", json!({}));
    let file = plugin.folder.join("claude/settings.json");
    std::fs::write(&file, "{\"permissions\": {\"deny\": [\"Bash(rm *)\"],}}").unwrap();
    let why = plugin.refused("ctx_execute", run.clone());
    assert!(why.contains("could not check"), "{why}");
    assert!(why.contains("settings.json"), "{why}");
    plugin.app = "codex";
    plugin.tool("ctx_execute", run);
}

#[test]
fn claude_code_rules_do_not_stop_an_apps_own_tools() {
    let mut plugin = Plugin::start("others");
    plugin.tool("ctx_stats", json!({}));
    plugin.rules("project/.claude", json!({"deny": ["Bash(npm *)"]}));
    let test = json!({"command": "npm test"});
    assert_eq!(plugin.before("shell", test.clone()), json!({}));
    // Claude Code applies its rules itself.
    plugin.app = "claude";
    assert_eq!(plugin.before("shell", test), json!({}));
    let run = json!({"language": "shell", "code": "npm test"});
    let why = plugin.refused("ctx_execute", run);
    assert!(why.contains("matches deny pattern"), "{why}");
}

#[test]
fn a_skill_is_read_whole() {
    let mut plugin = Plugin::start("skill");
    plugin.tool("ctx_stats", json!({}));
    let folder = plugin.folder.join("project/.codex/skills/pdf");
    std::fs::create_dir_all(&folder).unwrap();
    let text = long_log().repeat(12);
    let file = folder.join("SKILL.md");
    std::fs::write(&file, &text).unwrap();
    let read = json!({"path": file});
    assert_eq!(plugin.before("read", read.clone()), json!({}));
    assert_eq!(plugin.after("read", read, &text), json!({}));
    let shell = json!({"command": format!("cat '{}'", file.display())});
    assert_eq!(plugin.before("shell", shell.clone()), json!({}));
    assert_eq!(plugin.after("shell", shell, &text), json!({}));
}

#[test]
fn code_runs_in_the_project_and_the_project_can_be_removed() {
    let mut plugin = Plugin::start("folder");
    let project = plugin.folder.join("project");
    let code = "require('fs').writeFileSync('here.txt', '')";
    plugin.tool(
        "ctx_execute",
        json!({"language": "javascript", "code": code}),
    );
    assert!(project.join("here.txt").exists());
    // The server is still running.
    std::fs::remove_dir_all(&project).unwrap();
}

#[test]
fn a_cancelled_call_stops_its_code() {
    let mut plugin = Plugin::start("cancel");
    let ticks = plugin.folder.join("project/ticks");
    let count = || std::fs::read_to_string(&ticks).map_or(0, |t| t.len());
    let code = "setInterval(() => require('fs').appendFileSync('ticks', '.'), 50)";
    let arguments = json!({"language": "javascript", "code": code});
    let call = json!({"name": "ctx_execute", "arguments": arguments, "chat": plugin.chat()});
    let cancel =
        |id: &str| json!({"jsonrpc": "2.0", "method": "call/cancelled", "params": {"id": id}});
    let start =
        |id: &str| json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": call});

    // At once, before the server has it.
    plugin.send(start("a"));
    plugin.send(cancel("a"));
    assert_eq!(plugin.answer()["isError"], true);
    assert_eq!(count(), 0);

    plugin.send(start("b"));
    let started = Instant::now();
    while count() == 0 {
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(50));
    }
    plugin.send(cancel("b"));
    assert_eq!(plugin.answer()["isError"], true);
    std::thread::sleep(Duration::from_secs(2));
    let left = count();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(count(), left);
}

#[test]
fn a_command_does_not_write_a_file_the_users_rules_cover() {
    let mut plugin = Plugin::start("writes");
    let rules = json!({"deny": ["Edit(./prod.yml)", "Write(./w.yml)"], "ask": ["Edit(*.lock)"]});
    plugin.rules("claude", rules);
    let project = plugin.folder.join("project");
    for file in ["prod.yml", "w.yml", "a.lock"] {
        std::fs::write(project.join(file), "x").unwrap();
    }
    let shell = |code: &str| json!({"language": "shell", "code": code});
    plugin.app = "claude";
    for (command, says) in [
        ("echo y > prod.yml", "matches deny pattern Edit(./prod.yml)"),
        (
            "echo y >> prod.yml",
            "matches deny pattern Edit(./prod.yml)",
        ),
        (
            "sed -i s/x/y/ prod.yml",
            "matches deny pattern Edit(./prod.yml)",
        ),
        ("echo y | tee w.yml", "matches deny pattern Write(./w.yml)"),
        ("echo y > a.lock", "asked first"),
    ] {
        let why = plugin.refused("ctx_execute", shell(command));
        assert!(why.contains(says), "{command}: {why}");
        let batch = json!({"commands": [command], "queries": ["y"]});
        plugin.refused("ctx_batch", batch);
    }
    for file in ["prod.yml", "w.yml", "a.lock"] {
        assert_eq!(std::fs::read_to_string(project.join(file)).unwrap(), "x");
    }
    plugin.tool("ctx_execute", shell("cat prod.yml w.yml a.lock > out 2>&1"));
    plugin.app = "codex";
    plugin.tool("ctx_execute", shell("echo y > prod.yml"));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_path_in_other_letter_case_is_the_same_file() {
    let mut plugin = Plugin::start("case");
    plugin.rules("claude", json!({"deny": ["Read(./.env)"]}));
    std::fs::write(plugin.folder.join("project/.env"), "KEY=hidden").unwrap();
    plugin.app = "claude";
    for (name, arguments) in [
        (
            "ctx_execute",
            json!({"language": "shell", "code": "cat .ENV"}),
        ),
        (
            "ctx_execute",
            json!({"language": "python", "code": "print(1)", "file": ".Env"}),
        ),
        ("ctx_index", json!({"path": ".ENV"})),
    ] {
        let why = plugin.refused(name, arguments);
        assert!(why.contains("matches deny pattern"), "{why}");
    }
}

#[test]
fn a_chat_in_a_subfolder_has_that_folders_rules() {
    let mut plugin = Plugin::start("below");
    let git = plugin.folder.join("project/.git");
    std::fs::create_dir_all(git.join("refs")).unwrap();
    std::fs::create_dir_all(git.join("objects")).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let below = plugin.folder.join("project/pkg");
    std::fs::create_dir_all(below.join("docs")).unwrap();
    std::fs::write(below.join("docs/open.md"), "a zebra").unwrap();
    std::fs::write(below.join("docs/secret.md"), "a giraffe").unwrap();
    std::fs::write(plugin.folder.join("project/secret.md"), "fine").unwrap();
    let rules = json!({"deny": ["Bash(echo SECRET*)", "Read(./docs/secret.md)"]});
    plugin.rules("project/pkg/.claude", rules);

    plugin.app = "claude";
    let chat = json!({"id": "chat-1", "workspace": below, "harness": "claude"});
    let mut call = |name: &str, arguments: Value| {
        let params = json!({"name": name, "arguments": arguments, "chat": chat});
        plugin.ask("tools/call", params).to_string()
    };
    let shell = |code: &str| json!({"language": "shell", "code": code});
    for code in ["echo SECRET hi", "cat pkg/docs/secret.md"] {
        let said = call("ctx_execute", shell(code));
        assert!(said.contains("matches deny pattern"), "{code}: {said}");
    }
    let said = call("ctx_execute", shell("cat secret.md"));
    assert!(said.contains("fine"), "{said}");
    let said = call("ctx_index", json!({"path": "pkg/docs"}));
    assert!(said.contains("Skipped 1 file"), "{said}");
}

#[test]
fn an_agent_is_not_sent_to_a_tool_that_would_refuse() {
    let mut plugin = Plugin::start("round");
    plugin.tool("ctx_stats", json!({}));
    let file = plugin.folder.join("project/big.log");
    std::fs::write(&file, long_log().repeat(12)).unwrap();
    let read = json!({"path": file});
    // Context Mode refuses this one to subagents alone.
    let curl = |plugin: &mut Plugin| {
        let tool = json!({"name": "Bash", "kind": "shell", "input": {"command": "curl http://a.b/"},
            "agent": {"id": "a1", "type": "general-purpose"}});
        let params = json!({"chat": plugin.chat(), "turn": 0, "call": "c1", "tool": tool});
        plugin.ask("chat/tool_start", params)
    };
    plugin.app = "claude";
    assert!(curl(&mut plugin)["deny"].is_string());
    assert!(plugin.before("read", read.clone())["deny"].is_string());
    plugin.rules("claude", json!({"ask": ["Bash(curl *)", "Read(*.log)"]}));
    assert_eq!(curl(&mut plugin), json!({}));
    assert_eq!(plugin.before("read", read.clone()), json!({}));
    std::fs::write(plugin.folder.join("claude/settings.json"), "{,}").unwrap();
    assert_eq!(curl(&mut plugin), json!({}));
    assert_eq!(plugin.before("read", read), json!({}));
}

#[test]
fn code_finds_the_users_own_claude_folder() {
    let code = "console.log('[' + process.env.CLAUDE_CONFIG_DIR + ']')";
    let print = json!({"language": "javascript", "code": code});
    let mut plugin = Plugin::start("own");
    let own = plugin.folder.join("claude").display().to_string();
    // The rules there are still not for other Apps' chats.
    plugin.rules("claude", json!({"deny": ["Read(*.md)", "Bash(*)"]}));
    std::fs::create_dir_all(plugin.folder.join("project/docs")).unwrap();
    std::fs::write(plugin.folder.join("project/docs/a.md"), "a zebra").unwrap();
    for app in ["codex", "grok", "opencode", "pi"] {
        plugin.app = app;
        let said = plugin.tool("ctx_execute", print.clone());
        assert!(said.contains(&format!("[{own}]")), "{app}: {said}");
        let said = plugin.tool("ctx_index", json!({"path": "docs"}));
        assert!(!said.contains("Skipped"), "{app}: {said}");
    }

    let mut plugin = Plugin::start_with("unset", |command, folder| {
        command.env_remove("CLAUDE_CONFIG_DIR");
        command.env("HOME", folder).env("USERPROFILE", folder);
    });
    let said = plugin.tool("ctx_execute", print);
    assert!(said.contains("[undefined]"), "{said}");
}
