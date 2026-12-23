//! The user's Claude Code rules, from the settings files Context Mode reads
//! them from, and the ones it does not apply itself: those for `WebFetch`, and
//! `Read` without a path.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

#[derive(Debug, Default)]
pub struct Rules {
    pub deny: Vec<String>,
    pub ask: Vec<String>,
}

impl Rules {
    /// The rules for a project folder. A file that is there and cannot be read
    /// is an error, as it may hold a rule.
    pub fn read(project: &Path) -> Result<Self, String> {
        Self::from(&files(project))
    }

    fn from(files: &[PathBuf]) -> Result<Self, String> {
        let mut rules = Self::default();
        for file in files {
            let bytes = match std::fs::read(file) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(format!("{}: {e}", file.display())),
            };
            let text = String::from_utf8_lossy(&bytes);
            let settings = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("{}: {e}", file.display()))?;
            rules
                .add(&settings)
                .ok_or_else(|| format!("{}: its permissions are not valid", file.display()))?;
        }
        Ok(rules)
    }

    /// None when the settings are not as they should be.
    fn add(&mut self, settings: &Value) -> Option<()> {
        let Some(permissions) = settings.as_object()?.get("permissions") else {
            return Some(());
        };
        let permissions = permissions.as_object()?;
        for (name, rules) in [("deny", &mut self.deny), ("ask", &mut self.ask)] {
            if let Some(list) = permissions.get(name) {
                for rule in list.as_array()? {
                    rules.push(rule.as_str()?.to_string());
                }
            }
        }
        Some(())
    }

    /// Whether any rule is for this tool.
    pub fn name(&self, tool: &str) -> bool {
        let mut rules = self.deny.iter().chain(&self.ask);
        rules.any(|r| for_tool(r, tool).is_some())
    }

    /// The hook's answer for a page on `host`, or None without a rule for it.
    pub fn fetch(&self, host: &str) -> Option<Value> {
        self.first(|rule| {
            for_tool(rule, "WebFetch").is_some_and(|scope| {
                all(scope)
                    || scope
                        .strip_prefix("domain:")
                        .is_some_and(|d| domain(d, host))
            })
        })
    }

    /// The hook's answer for reading any file at all.
    pub fn any_read(&self) -> Option<Value> {
        self.first(|rule| for_tool(rule, "Read").is_some_and(all))
    }

    fn first(&self, covers: impl Fn(&str) -> bool) -> Option<Value> {
        let find = |rules: &[String]| rules.iter().find(|r| covers(r)).cloned();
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

/// Where Context Mode looks: the root of the project's repository, or the
/// project itself outside one, and the user's own folder.
fn files(project: &Path) -> Vec<PathBuf> {
    let root = project
        .ancestors()
        .find(|f| f.join(".git/HEAD").exists() || f.join(".git").is_file())
        .unwrap_or(project)
        .join(".claude");
    let user = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(crate::words::home()?.join(".claude")));
    let mut files = vec![root.join("settings.local.json"), root.join("settings.json")];
    files.extend(user.map(|f| f.join("settings.json")));
    files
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

/// Whether `text` is `pattern`, where a `*` stands for anything.
fn wild(pattern: &str, text: &str) -> bool {
    let Some((start, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(start) else {
        return false;
    };
    let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
    for part in middle.split('*') {
        match text.find(part) {
            Some(at) => text = &text[at + part.len()..],
            None => return false,
        }
    }
    text.ends_with(end)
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

    #[test]
    fn a_fetch_is_held_against_deny_rules_and_then_ask_rules() {
        let rules = |deny: &str, ask: &str| Rules {
            deny: vec![deny.into()],
            ask: vec![ask.into()],
        };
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
            Rules::from(std::slice::from_ref(&file))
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
        assert_eq!(some.deny, ["Read"]);
        std::fs::remove_file(&file).unwrap();
        assert!(Rules::from(&[file]).is_ok());
    }
}
