//! The user's Claude Code rules, from the settings files they are in. Those for
//! files and web pages are applied here; Context Mode applies those for `Bash`.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

#[derive(Debug)]
struct Rule {
    text: String,
    /// The files it is for, as a whole path with wildcards.
    files: String,
}

#[derive(Debug, Default)]
pub struct Rules {
    /// The root of the repository, where Context Mode runs code.
    pub root: PathBuf,
    deny: Vec<Rule>,
    ask: Vec<Rule>,
}

/// A settings file, the folder a `/` in its rules stands for, and the one its
/// other paths begin in.
type Source = (PathBuf, PathBuf, PathBuf);

impl Rules {
    /// The rules for a chat in this folder. A file that is there and cannot be
    /// read is an error, as it may hold a rule.
    pub fn read(project: &Path) -> Result<Self, String> {
        let root = project
            .ancestors()
            .find(|f| f.join(".git/HEAD").exists() || f.join(".git").is_file())
            .unwrap_or(project);
        let mut rules = Self::from(&sources(project, root))?;
        rules.root = root.to_path_buf();
        Ok(rules)
    }

    fn from(sources: &[Source]) -> Result<Self, String> {
        let mut rules = Self::default();
        for source in sources {
            let file = &source.0;
            let bytes = match std::fs::read(file) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{}: {e}", file.display())),
            };
            let text = String::from_utf8_lossy(&bytes);
            let settings = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("{}: {e}", file.display()))?;
            rules
                .add(&settings, source)
                .ok_or_else(|| format!("{}: its permissions are not valid", file.display()))?;
        }
        Ok(rules)
    }

    /// None when the settings are not as they should be.
    fn add(&mut self, settings: &Value, source: &Source) -> Option<()> {
        let Some(permissions) = settings.as_object()?.get("permissions") else {
            return Some(());
        };
        let permissions = permissions.as_object()?;
        for (name, rules) in [("deny", &mut self.deny), ("ask", &mut self.ask)] {
            if let Some(list) = permissions.get(name) {
                for rule in list.as_array()? {
                    let text = rule.as_str()?.to_string();
                    let scope = text.split_once('(').map_or("", |(_, s)| s);
                    let files = pattern(scope.trim_end_matches(')').trim(), source);
                    rules.push(Rule { text, files });
                }
            }
        }
        Some(())
    }

    /// Whether any rule is for this tool.
    pub fn name(&self, tool: &str) -> bool {
        let mut rules = self.deny.iter().chain(&self.ask);
        rules.any(|r| for_tool(&r.text, tool).is_some())
    }

    /// The hook's answer for a page on `host`, or None without a rule for it.
    pub fn fetch(&self, host: &str) -> Option<Value> {
        self.first(|rule| {
            for_tool(&rule.text, "WebFetch").is_some_and(|scope| {
                all(scope)
                    || scope
                        .strip_prefix("domain:")
                        .is_some_and(|d| domain(d, host))
            })
        })
    }

    /// The hook's answer for what one of these tools does with these files.
    pub fn files(&self, tools: &[&str], files: &[String]) -> Option<Value> {
        let files: Vec<String> = files.iter().map(|f| plain(f)).collect();
        self.first(|rule| {
            let mut scopes = tools.iter().filter_map(|t| for_tool(&rule.text, t));
            scopes.any(|scope| files.iter().any(|f| all(scope) || covers(&rule.files, f)))
        })
    }

    /// These rules as one settings file for Context Mode, which reads none in a
    /// folder below the repository's root and takes paths to begin there.
    pub fn settings(&self) -> Value {
        let root = format!("{}/", plain(&self.root.to_string_lossy()));
        let list = |rules: &[Rule]| -> Vec<String> {
            let text = |rule: &Rule| match for_tool(&rule.text, "Read") {
                Some(scope) if !all(scope) => match rule.files.strip_prefix(&root) {
                    Some(files) => format!("Read(./{files})"),
                    None if cfg!(windows) => format!("Read({})", rule.files),
                    None => format!("Read(//{})", rule.files),
                },
                _ => rule.text.clone(),
            };
            rules.iter().map(text).collect()
        };
        json!({"permissions": {"deny": list(&self.deny), "ask": list(&self.ask)}})
    }

    fn first(&self, covers: impl Fn(&Rule) -> bool) -> Option<Value> {
        let find = |rules: &[Rule]| rules.iter().find(|r| covers(r)).map(|r| r.text.clone());
        let (decision, why) = if let Some(rule) = find(&self.deny) {
            let why = format!("Blocked by security policy: matches deny pattern {rule}");
            ("deny", why)
        } else {
            let rule = find(&self.ask)?;
            ("ask", format!("This call matches your ask rule {rule}"))
        };
        Some(json!({"hookSpecificOutput":
            {"permissionDecision": decision, "permissionDecisionReason": why}}))
    }
}

/// Where Claude Code looks, which is the chat's folder and the user's own, and
/// where Context Mode does, which is the root of the project's repository.
fn sources(project: &Path, root: &Path) -> Vec<Source> {
    let mut sources = Vec::new();
    let mut add = |folder: &Path, slash: &Path, name: &str, start: &Path| {
        sources.push((folder.join(name), slash.into(), start.into()));
    };
    let both = [project, root];
    for folder in &both[..if root == project { 1 } else { 2 }] {
        for name in ["settings.local.json", "settings.json"] {
            add(&folder.join(".claude"), folder, name, folder);
        }
    }
    let user = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(crate::words::home()?.join(".claude")));
    if let Some(user) = user {
        add(&user, &user, "settings.json", project);
    }
    sources
}

/// The whole path a rule's own stands for.
fn pattern(scope: &str, (_, slash, start): &Source) -> String {
    let in_folder = |folder: &Path, rest: &str| format!("{}/{rest}", folder.to_string_lossy());
    let whole = if let Some(rest) = scope.strip_prefix("//") {
        match rest.split_once('/') {
            Some((drive, rest)) if cfg!(windows) && drive.len() == 1 => {
                format!("{}:/{rest}", drive.to_uppercase())
            }
            _ => format!("/{rest}"),
        }
    } else if let Some(rest) = scope.strip_prefix("~/") {
        in_folder(&crate::words::home().unwrap_or_default(), rest)
    } else if let Some(rest) = scope.strip_prefix('/') {
        in_folder(slash, rest)
    } else if Path::new(scope).is_absolute() {
        scope.to_string()
    } else {
        // A name alone is for any folder.
        let name = scope.strip_suffix("/**").unwrap_or(scope);
        let deep = !name.trim_end_matches('/').contains('/');
        in_folder(start, &format!("{}{scope}", if deep { "**/" } else { "" }))
    };
    plain(&whole)
}

/// A whole path without `.`, `..` and the first `/`.
fn plain(path: &str) -> String {
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    };
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// Whether a file, or a folder it is in, is one the pattern is for.
fn covers(pattern: &str, file: &str) -> bool {
    fn same(pattern: &[&str], file: &[&str]) -> bool {
        match (pattern, file) {
            ([], _) => true,
            (["**"], _) => !file.is_empty(),
            (["**", rest @ ..], _) => (0..=file.len()).any(|i| same(rest, &file[i..])),
            ([p, pattern @ ..], [f, file @ ..]) => wild(p, f) && same(pattern, file),
            _ => false,
        }
    }
    // As Claude Code compares them, and as these systems find files.
    let any_case = cfg!(any(windows, target_os = "macos"));
    let case = |s: &str| if any_case { s.to_lowercase() } else { s.into() };
    let (pattern, file) = (case(pattern), case(file));
    same(
        &pattern.split('/').collect::<Vec<_>>(),
        &file.split('/').collect::<Vec<_>>(),
    )
}

/// What a rule for this tool says in its parentheses, empty without them. A
/// rule may name tools with a wildcard.
fn for_tool<'a>(rule: &'a str, tool: &str) -> Option<&'a str> {
    let (name, scope) = rule.split_once('(').unwrap_or((rule, ""));
    wild(name.trim(), tool).then(|| scope.strip_suffix(')').unwrap_or(scope).trim())
}

fn all(scope: &str) -> bool {
    scope.is_empty() || scope == "*"
}

/// Whether a host is one that `domain:` with this pattern covers.
fn domain(pattern: &str, host: &str) -> bool {
    let plain = |s: &str| s.trim().trim_end_matches('.').to_lowercase();
    let (pattern, host) = (plain(pattern), plain(host));
    // Elsewhere a `*` stays between two dots.
    let same = |pattern: &str, host: &str| {
        pattern.split('.').count() == host.split('.').count()
            && pattern
                .split('.')
                .zip(host.split('.'))
                .all(|(p, h)| wild(p, h))
    };
    match pattern.strip_prefix("*.") {
        _ if pattern == "*" => true,
        Some(rest) => host
            .match_indices('.')
            .any(|(i, _)| same(rest, &host[i + 1..])),
        None => same(&pattern, &host),
    }
}

/// Whether `text` is `pattern`, where a `*` stands for anything and a `?` for
/// one letter.
fn wild(pattern: &str, text: &str) -> bool {
    let mut pattern = pattern.chars();
    match pattern.next() {
        None => text.is_empty(),
        Some('*') => {
            let mut ends = text.char_indices().map(|(i, _)| i).chain([text.len()]);
            ends.any(|i| wild(pattern.as_str(), &text[i..]))
        }
        Some(p) => {
            let mut text = text.chars();
            text.next().is_some_and(|c| p == '?' || p == c) && wild(pattern.as_str(), text.as_str())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_domain_rule_covers_the_hosts_claude_codes_docs_say() {
        for (pattern, host, covers) in [
            ("example.com", "example.com", true),
            ("Example.com.", "EXAMPLE.com", true),
            ("example.com", "example.com.", true),
            ("example.com", "api.example.com", false),
            ("example.com", "notexample.com", false),
            ("*.example.com", "a.b.example.com", true),
            ("*.example.com", "example.com", false),
            ("example.*", "example.org", true),
            ("example.*", "example.evil.com", false),
            ("api-*.example.com", "api-1.example.com", true),
            ("*", "example.com", true),
        ] {
            assert_eq!(domain(pattern, host), covers, "{pattern} {host}");
        }
    }

    fn rules(deny: &str, ask: &str) -> Rules {
        let mut rules = Rules {
            root: "/work".into(),
            ..Rules::default()
        };
        let settings = json!({"permissions": {"deny": [deny], "ask": [ask]}});
        let source = ("".into(), "/work/sub".into(), "/work/sub".into());
        rules.add(&settings, &source).unwrap();
        rules
    }

    #[test]
    fn a_path_rule_covers_the_files_it_does_in_claude_code() {
        let home = crate::words::home().unwrap().join("key");
        for (rule, file, covers) in [
            ("./a", "/work/sub/a", true),
            ("./a", "/work/a", false),
            ("./a", "/work/sub/x/../a", true),
            ("./a", "/work/sub/x/a", false),
            ("a", "/work/sub/x/a", true),
            ("a", "/work/sub/a/b/c", true),
            ("a", "/work/a", false),
            ("*.k?y", "/work/sub/x/a.key", true),
            ("a/**", "/work/sub/x/a/b", true),
            ("a/**", "/work/sub/a", false),
            ("a/b", "/work/sub/x/a/b", false),
            ("a/**/b", "/work/sub/a/b", true),
            ("/a", "/work/sub/a", true),
            ("/a", "/work/sub/x/a", false),
            ("//work/a", "/work/a", true),
            ("//work/*/a", "/work/x/y/a", false),
            ("~/key", home.to_str().unwrap(), true),
            ("*", "/other", true),
            (
                "./A",
                "/work/sub/a",
                cfg!(any(windows, target_os = "macos")),
            ),
        ] {
            let read = rules(&format!("Read({rule})"), "Read(none)");
            let said = read.files(&["Read"], &[file.to_string()]);
            assert_eq!(said.is_some(), covers, "{rule} {file}");
            assert!(read
                .files(&["Edit", "Write"], &[file.to_string()])
                .is_none());
        }
        if cfg!(windows) {
            for rule in ["Read(//c/w/a)", "Read(C:/w/a)", "Read(C:\\w\\a)"] {
                let said = rules(rule, "Read(none)").files(&["Read"], &["c:\\w\\a".into()]);
                assert!(said.is_some(), "{rule}");
            }
        }
        assert!(rules("Read", "Edit").files(&["Read"], &[]).is_none());
    }

    #[test]
    fn context_mode_gets_paths_from_the_repositorys_root() {
        let settings = |rule: &str| {
            let settings = rules(rule, "Read").settings();
            assert_eq!(settings["permissions"]["ask"][0], "Read");
            settings["permissions"]["deny"][0].clone()
        };
        assert_eq!(settings("Bash(rm ./a)"), "Bash(rm ./a)");
        assert_eq!(settings("Read(./a/)"), "Read(./sub/a)");
        assert_eq!(settings("Read(a)"), "Read(./sub/**/a)");
        assert_eq!(settings("Read(../a)"), "Read(./a)");
        let other = if cfg!(windows) {
            "Read(C:/a)"
        } else {
            "Read(//c/a)"
        };
        assert_eq!(settings("Read(//c/a)"), other);
    }

    #[test]
    fn a_fetch_is_held_against_deny_rules_and_then_ask_rules() {
        let decision = |rules: Rules| {
            let said = rules.fetch("a.com")?;
            Some(said["hookSpecificOutput"]["permissionDecision"].clone())
        };
        for all in ["WebFetch", "WebFetch(*)", "WebFetch(domain:*)", "Web*", "*"] {
            assert_eq!(decision(rules(all, "WebFetch")).unwrap(), "deny", "{all}");
            assert_eq!(decision(rules("Bash", all)).unwrap(), "ask", "{all}");
        }
        let others = rules("WebFetch(domain:b.com)", "WebSearch");
        assert!(others.name("WebFetch"));
        assert!(decision(others).is_none());
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_is_an_error() {
        let file = std::env::temp_dir().join(format!("ctx-rules-{}.json", std::process::id()));
        let read = |text: &str| {
            std::fs::write(&file, text).unwrap();
            Rules::from(&[(file.clone(), "".into(), "".into())])
        };
        for bad in [
            "",
            "{\"permissions\": {},}",
            "[]",
            "{\"permissions\": null}",
            "{\"permissions\": {\"deny\": \"Bash\"}}",
            "{\"permissions\": {\"ask\": [1]}}",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
        assert!(read("{}").is_ok());
        let some = read("\u{feff}{\"permissions\": {\"deny\": [\"Read\"]}}").unwrap();
        assert_eq!(some.deny[0].text, "Read");
        std::fs::remove_file(&file).unwrap();
        assert!(Rules::from(&[(file, "".into(), "".into())]).is_ok());
    }
}
