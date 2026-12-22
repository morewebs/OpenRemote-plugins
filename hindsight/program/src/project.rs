//! Which project a chat's folder belongs to, read off disk the way Hindsight's
//! coding agent integrations name their banks: every linked worktree of a
//! repository answers with the main repository's name.

use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

/// The folder's own name (`{project}`).
pub fn folder_name(dir: &Path) -> String {
    let name = dir.file_name().map(|n| n.to_string_lossy());
    // NFC, so a name macOS hands over decomposed makes the same bank.
    name.map_or_else(|| "unknown".into(), |n| n.nfc().collect())
}

/// The repository's name, or None outside git. An error means there is a
/// repository that could not be read: guessing a name would fork its memory.
pub fn repo_name(dir: &Path) -> Result<Option<String>, String> {
    for at in dir.ancestors() {
        let dot_git = at.join(".git");
        let git_dir = if dot_git.is_file() {
            linked_git_dir(at, &dot_git)?
        } else if dot_git.join("HEAD").is_file() {
            dot_git
        } else if is_git_dir(at) {
            at.to_path_buf()
        } else {
            continue;
        };
        let common = match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(path) => tidy(&git_dir.join(path.trim())),
            Err(_) => tidy(&git_dir),
        };
        return Ok(Some(name_of(&common)));
    }
    Ok(None)
}

/// Where a `.git` file (a linked worktree's or a submodule's) points.
fn linked_git_dir(at: &Path, dot_git: &Path) -> Result<PathBuf, String> {
    let text = std::fs::read_to_string(dot_git)
        .map_err(|e| format!("{} can't be read: {e}", dot_git.display()))?;
    let target = text
        .trim()
        .strip_prefix("gitdir:")
        .map(|path| tidy(&at.join(path.trim())))
        .filter(|path| path.is_dir());
    target.ok_or_else(|| format!("{} does not lead to a git directory", dot_git.display()))
}

fn is_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

fn name_of(common: &Path) -> String {
    let name = folder_name(common);
    // `<repo>/.git`, or a bare repository hidden in a hub folder (`hub/.bare`).
    let inside = name == ".git" || (name.starts_with('.') && is_bare(common));
    match common.parent() {
        Some(parent) if inside => folder_name(parent),
        _ => name,
    }
}

fn is_bare(common: &Path) -> bool {
    let config = std::fs::read_to_string(common.join("config")).unwrap_or_default();
    config.lines().any(|line| {
        let line: String = line.split_whitespace().collect();
        line.eq_ignore_ascii_case("bare=true")
    })
}

/// The path with `.` and `..` worked out.
fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("hsp-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Scratch(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let ran = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(ran.status.success(), "git {args:?}: {ran:?}");
    }

    fn repo(at: &Path) {
        std::fs::create_dir_all(at).unwrap();
        git(at, &["init", "-q", "-b", "main"]);
        git(at, &["commit", "-q", "--allow-empty", "-m", "init"]);
    }

    fn named(dir: &Path) -> String {
        repo_name(dir).unwrap().expect("in a repository")
    }

    #[test]
    fn a_repository_and_its_worktrees_share_the_main_name() {
        let s = Scratch::new("worktrees");
        let main = s.0.join("shop");
        repo(&main);
        std::fs::create_dir_all(main.join("src/deep")).unwrap();
        git(&main, &["worktree", "add", "-q", "../shop.login"]);
        git(&main, &["worktree", "add", "-q", "inside/fix"]);
        assert_eq!(named(&main), "shop");
        assert_eq!(named(&main.join("src/deep")), "shop");
        assert_eq!(named(&s.0.join("shop.login")), "shop");
        assert_eq!(named(&main.join("inside/fix")), "shop");
        assert_eq!(named(&main.join(".git")), "shop");
    }

    #[test]
    fn bare_repositories_and_submodules() {
        let s = Scratch::new("bare");
        repo(&s.0.join("source"));
        git(&s.0, &["clone", "-q", "--bare", "source", "hub/.bare"]);
        git(
            &s.0.join("hub/.bare"),
            &["worktree", "add", "-q", "../main"],
        );
        assert_eq!(named(&s.0.join("hub/main")), "hub");
        git(&s.0, &["clone", "-q", "--bare", "source", "kept.git"]);
        git(&s.0.join("kept.git"), &["worktree", "add", "-q", "../tree"]);
        assert_eq!(named(&s.0.join("tree")), "kept.git");

        let outer = s.0.join("outer");
        repo(&outer);
        git(&outer, &["submodule", "add", "-q", "../source", "lib"]);
        assert_eq!(named(&outer.join("lib")), "lib");
    }

    #[test]
    fn a_broken_link_is_an_error_not_a_guess() {
        let s = Scratch::new("broken");
        std::fs::write(s.0.join(".git"), "gitdir: nowhere").unwrap();
        assert!(repo_name(&s.0).is_err());
    }
}
