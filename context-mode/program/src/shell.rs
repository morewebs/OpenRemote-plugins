//! The files a shell command names to the commands that Claude Code holds
//! against the user's `Read` rules. Only what is written out is found, not what
//! a variable, a wildcard or a script comes to.

use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

const READERS: [&str; 5] = ["cat", "head", "tail", "sed", "tee"];
/// These run their arguments as commands.
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "eval"];
/// Commands inside commands beyond this many are read as if beside them.
const DEEPEST: usize = 50;

/// The files `code` reads when it is run in `folder`, each once.
pub fn files_read(code: &str, folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    read(code, folder, 0, &mut found);
    found
}

fn read(code: &str, folder: &Path, depth: usize, found: &mut Vec<String>) {
    let code = code.replace("\r\n", "\n");
    let mut shell = Shell {
        text: code.chars().peekable(),
        depth,
        heredocs: Vec::new(),
        found,
    };
    shell.commands(None, folder.to_path_buf());
}

/// What the word that is being read is for.
#[derive(Default)]
enum Use {
    #[default]
    Argument,
    Input,
    /// An output file, or text given as input.
    Other,
    HeredocEnd,
}

#[derive(Default)]
struct Command {
    words: Vec<String>,
    word: Option<String>,
    next: Use,
    folder: PathBuf,
}

impl Command {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }
}

struct Shell<'a> {
    text: Peekable<Chars<'a>>,
    depth: usize,
    /// The last lines of the heredocs that begin after this line.
    heredocs: Vec<String>,
    found: &'a mut Vec<String>,
}

impl Shell<'_> {
    /// Read commands up to `end`, or all there are.
    fn commands(&mut self, end: Option<char>, folder: PathBuf) {
        if self.depth > DEEPEST {
            return;
        }
        self.depth += 1;
        let mut now = Command {
            folder,
            ..Command::default()
        };
        while let Some(c) = self.text.next() {
            if Some(c) == end {
                break;
            }
            let peek = self.text.peek().copied();
            match c {
                '\\' => match self.text.next() {
                    Some('\n') | None => {}
                    Some(c) => now.push(c),
                },
                '\'' => {
                    now.word.get_or_insert_default();
                    for c in self.text.by_ref().take_while(|c| *c != '\'') {
                        now.push(c);
                    }
                }
                '"' => self.quoted(&mut now),
                '`' => self.commands(Some('`'), now.folder.clone()),
                '$' if peek == Some('(') => {
                    now.push(c);
                    self.inner(&now);
                }
                '$' if matches!(peek, Some('\'' | '"')) => {}
                '#' if now.word.is_none() => while self.text.next_if(|c| *c != '\n').is_some() {},
                '&' if peek == Some('>') => self.end_word(&mut now),
                '<' | '>' => self.redirect(c, &mut now),
                '(' => {
                    self.end_command(&mut now);
                    self.commands(Some(')'), now.folder.clone());
                }
                ';' | '|' | '&' | ')' => self.end_command(&mut now),
                '\n' => {
                    self.end_command(&mut now);
                    self.skip_heredocs();
                }
                c if c.is_whitespace() => self.end_word(&mut now),
                c => now.push(c),
            }
        }
        self.end_command(&mut now);
        self.depth -= 1;
    }

    /// The commands in the parentheses that open here.
    fn inner(&mut self, now: &Command) {
        self.text.next();
        self.commands(Some(')'), now.folder.clone());
    }

    fn quoted(&mut self, now: &mut Command) {
        now.word.get_or_insert_default();
        while let Some(c) = self.text.next() {
            match c {
                '"' => return,
                '\\' => match self.text.next() {
                    Some('\n') | None => {}
                    Some(c) => {
                        if !"$`\"\\".contains(c) {
                            now.push('\\');
                        }
                        now.push(c);
                    }
                },
                '`' => self.commands(Some('`'), now.folder.clone()),
                '$' if self.text.peek() == Some(&'(') => {
                    now.push(c);
                    self.inner(now);
                }
                c => now.push(c),
            }
        }
    }

    fn redirect(&mut self, c: char, now: &mut Command) {
        // The number in `2>` is no argument.
        if now
            .word
            .as_ref()
            .is_some_and(|w| w.chars().all(|c| c.is_ascii_digit()))
        {
            now.word = None;
        }
        self.end_word(now);
        if self.text.peek() == Some(&'(') {
            return self.inner(now);
        }
        let mut is = |c: char| self.text.next_if_eq(&c).is_some();
        now.next = if c == '>' {
            let _ = is('>') || is('|') || is('&');
            Use::Other
        } else if is('&') {
            Use::Other
        } else if is('<') {
            if is('<') {
                Use::Other
            } else {
                is('-');
                Use::HeredocEnd
            }
        } else {
            is('>');
            Use::Input
        };
    }

    /// A heredoc's text is no command.
    fn skip_heredocs(&mut self) {
        for end in std::mem::take(&mut self.heredocs) {
            let mut rest = self.text.clone();
            while rest.peek().is_some() {
                let line: String = rest.by_ref().take_while(|c| *c != '\n').collect();
                if line.trim_start_matches('\t') == end {
                    self.text = rest;
                    break;
                }
            }
        }
    }

    fn end_word(&mut self, now: &mut Command) {
        let Some(word) = now.word.take() else { return };
        match std::mem::take(&mut now.next) {
            Use::Argument => now.words.push(word),
            Use::Input => self.file(&word, &now.folder),
            Use::Other => {}
            Use::HeredocEnd => self.heredocs.push(word),
        }
    }

    fn end_command(&mut self, now: &mut Command) {
        self.end_word(now);
        now.next = Use::Argument;
        let words = std::mem::take(&mut now.words);
        if words.first().is_some_and(|w| w == "cd") {
            let to = words[1..].iter().find(|w| !w.starts_with('-'));
            now.folder = now.folder.join(path(to.map_or("~", |w| w)));
        }
        // Anywhere in the command, as in `sudo cat` and `xargs cat`.
        let at = |names: &[&str]| words.iter().position(|w| names.contains(&&*program(w)));
        if let Some(at) = at(&READERS) {
            for file in operands(&program(&words[at]), &words[at + 1..]) {
                self.file(file, &now.folder);
            }
        }
        if let Some(at) = at(&SHELLS).filter(|_| self.depth <= DEEPEST) {
            for word in &words[at + 1..] {
                read(word, &now.folder, self.depth, self.found);
            }
        }
    }

    fn file(&mut self, word: &str, folder: &Path) {
        let file = folder.join(path(word)).to_string_lossy().into_owned();
        if !word.is_empty() && word != "-" && !self.found.contains(&file) {
            self.found.push(file);
        }
    }
}

/// A program's name without its folder.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let name = name.to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// The arguments of a reader that are files.
fn operands<'a>(reader: &str, words: &'a [String]) -> Vec<&'a str> {
    // Letters and long names of the options that take the next word.
    let (short, long): (&str, &[&str]) = match reader {
        "head" | "tail" => ("ncs", &["--lines", "--bytes", "--pid", "--sleep-interval"]),
        "sed" => ("efl", &["--expression", "--file", "--line-length"]),
        _ => ("", &[]),
    };
    // What follows sed's `-i` in one word is a file ending.
    let letters = |word: &str| -> String {
        let letters = word.strip_prefix('-').filter(|w| !w.starts_with('-'));
        letters
            .and_then(|w| w.split('i').next())
            .unwrap_or("")
            .into()
    };
    let gives_script = |word: &String| {
        letters(word).contains(['e', 'f'])
            || word.starts_with("--expression")
            || word.starts_with("--file")
    };
    let mut script = reader == "sed" && !words.iter().any(gives_script);
    let mut files = Vec::new();
    let mut options = true;
    let mut words = words.iter();
    while let Some(word) = words.next() {
        if options && word == "--" {
            options = false;
        } else if options && word.starts_with('-') {
            let last = letters(word);
            if long.contains(&&**word)
                || last.len() + 1 == word.len() && last.ends_with(|c| short.contains(c))
            {
                words.next();
            }
        } else if script {
            script = false;
        } else {
            files.push(&**word);
        }
    }
    files
}

/// A path as the system knows it.
fn path(word: &str) -> PathBuf {
    for home in ["~", "$HOME", "${HOME}"] {
        if let Some(rest) = word.strip_prefix(home) {
            if rest.is_empty() || rest.starts_with('/') {
                let folder = crate::words::home().unwrap_or_default();
                return folder.join(rest.trim_start_matches('/'));
            }
        }
    }
    // Git Bash's `/c/folder`.
    if let (true, Some(rest)) = (cfg!(windows), word.strip_prefix('/')) {
        let (drive, rest) = rest.split_once('/').unwrap_or((rest, ""));
        if drive.len() == 1 && drive.chars().all(|c| c.is_ascii_alphabetic()) {
            return PathBuf::from(format!("{drive}:/{rest}"));
        }
    }
    PathBuf::from(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(code: &str) -> Vec<String> {
        files_read(code, Path::new("/w"))
            .iter()
            .map(|f| f.replace('\\', "/"))
            .collect()
    }

    #[test]
    fn files_named_to_a_reader_are_found() {
        for code in [
            "cat .env",
            "cat -n '.env' | wc -l",
            "echo hi; /bin/cat \".env\"",
            "\\cat .env 2>/dev/null",
            "head -n 5 .env",
            "tail -qn 5 -- .env",
            "sed -n '1,5p' .env",
            "sed -ne 1p -e 2p .env",
            "sed -i.bak s/a/b/ .env",
            "echo x | tee -a .env",
            "grep KEY < .env",
            "x=$(<.env)",
            "while read l; do echo $l; done <.env",
            "echo \"it is $(cat .env)\"",
            "echo `cat .env`",
            "diff <(cat .env) /dev/null",
            "(cd sub; ls); cat .env",
            "cd sub && cat ../w/.env ../.env",
            "sudo timeout 5 cat .env",
            "bash -c 'cat .env'",
            "if true; then\n  cat .env\nfi",
            "# don't\ncat .env",
            "echo $((1<<2))\ncat .env",
            "cat \\\n  .env",
            "cat <<EOF\ndon't\nEOF\ncat .env",
            "cat&>/dev/null .env",
        ] {
            let found = found(code);
            assert!(
                found
                    .iter()
                    .any(|f| f == "/w/.env" || f == "/w/sub/../.env"),
                "{code}: {found:?}"
            );
        }
        let home = crate::words::home().unwrap().join("key");
        for code in ["cat ~/key", "cat \"$HOME/key\"", "cd; cat key"] {
            assert_eq!(files_read(code, Path::new("/w")), [home.to_string_lossy()]);
        }
        if cfg!(windows) {
            assert_eq!(found("cat /c/a/.env"), ["c:/a/.env"]);
        }
    }

    #[test]
    fn what_no_reader_opens_is_not_found() {
        for code in [
            "ls .env",
            "git commit -m 'cat .env'",
            "echo cat > .env",
            "head -n 5 2>.env",
            "sed 5p",
            "cat <<EOF\ncat .env\nEOF",
            "cat <<'EOF' > a.md\n$(cat .env)\nEOF",
            "wc <<< .env",
            "cat -",
            "# cat .env",
        ] {
            assert_eq!(found(code), [""; 0], "{code}");
        }
        assert_eq!(found("cd sub && cat .env"), ["/w/sub/.env"]);
        assert_eq!(found("cat a a b"), ["/w/a", "/w/b"]);
    }

    #[test]
    fn code_of_any_depth_is_read() {
        found(&"(".repeat(200_000));
        found(&"$(".repeat(200_000));
        found(&"bash ".repeat(2_000));
    }
}
