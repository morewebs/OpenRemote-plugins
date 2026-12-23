//! The files a shell command names to the commands that Claude Code holds
//! against the user's `Read` and `Edit` rules. Only what is written out is
//! found, not what a variable, a wildcard or a script comes to.

use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

const READERS: [&str; 5] = ["cat", "head", "tail", "sed", "tee"];
/// These run their arguments as commands.
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "eval"];
/// Words a command may follow.
const BEFORE: [&str; 9] = [
    "{", "!", "if", "elif", "while", "until", "then", "else", "do",
];
/// Commands inside commands beyond this many are read as if beside them.
const DEEPEST: usize = 50;

/// Files by what is done with them, each once.
#[derive(Default)]
pub struct Files {
    pub read: Vec<String>,
    pub written: Vec<String>,
}

/// Add the files `code` reads and writes when it is run in `folder`.
pub fn files(code: &str, folder: &Path, found: &mut Files) {
    read(code, folder, 0, found);
}

fn read(code: &str, folder: &Path, depth: usize, found: &mut Files) {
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
    Output,
    /// Text given as input, or the number of an open file.
    Other,
    HeredocEnd,
}

#[derive(Default)]
struct Command {
    words: Vec<String>,
    word: Option<String>,
    /// Whether any of the word was quoted.
    quoted: bool,
    next: Use,
    folder: PathBuf,
}

impl Command {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }
}

struct Heredoc {
    /// Its last line, and whether that was quoted.
    end: String,
    quoted: bool,
    /// Whether a shell reads it.
    runs: bool,
}

struct Shell<'a> {
    text: Peekable<Chars<'a>>,
    depth: usize,
    /// The heredocs that begin after this line.
    heredocs: Vec<Heredoc>,
    found: &'a mut Files,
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
            now.quoted |= matches!(c, '\'' | '"') || c == '\\' && peek != Some('\n');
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
                '"' => self.quoted(&mut now, Some('"')),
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
                    self.skip_heredocs(&now.folder);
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

    /// Text up to `end`, or all there is, in which only `$(` and '`' begin
    /// commands.
    fn quoted(&mut self, now: &mut Command, end: Option<char>) {
        now.word.get_or_insert_default();
        while let Some(c) = self.text.next() {
            match c {
                c if Some(c) == end => return,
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
            let _ = is('>') || is('|');
            let number = is('&') && self.text.peek().is_some_and(|c| "-0123456789".contains(*c));
            if number {
                Use::Other
            } else {
                Use::Output
            }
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

    /// A heredoc's text is no command, unless a shell reads it. Commands inside
    /// it still run, if its end was not quoted.
    fn skip_heredocs(&mut self, folder: &Path) {
        for Heredoc { end, quoted, runs } in std::mem::take(&mut self.heredocs) {
            let mut rest = self.text.clone();
            let mut body = String::new();
            while rest.peek().is_some() {
                let line: String = rest.by_ref().take_while(|c| *c != '\n').collect();
                if line.trim_start_matches('\t') == end {
                    self.text = rest;
                    if runs {
                        read(&body, folder, self.depth, self.found);
                    } else if !quoted {
                        let mut inside = Shell {
                            text: body.chars().peekable(),
                            depth: self.depth,
                            heredocs: Vec::new(),
                            found: self.found,
                        };
                        let mut now = Command {
                            folder: folder.to_path_buf(),
                            ..Command::default()
                        };
                        inside.quoted(&mut now, None);
                    }
                    break;
                }
                body.push_str(&line);
                body.push('\n');
            }
        }
    }

    fn end_word(&mut self, now: &mut Command) {
        let quoted = std::mem::take(&mut now.quoted);
        let Some(word) = now.word.take() else { return };
        match std::mem::take(&mut now.next) {
            Use::Argument => now.words.push(word),
            Use::Input => add(&mut self.found.read, &word, &now.folder),
            Use::Output => add(&mut self.found.written, &word, &now.folder),
            Use::Other => {}
            Use::HeredocEnd => self.heredocs.push(Heredoc {
                end: word,
                quoted,
                runs: now.words.iter().any(|w| SHELLS.contains(&&*program(w))),
            }),
        }
    }

    fn end_command(&mut self, now: &mut Command) {
        self.end_word(now);
        now.next = Use::Argument;
        let words = std::mem::take(&mut now.words);
        let mut rest = words.iter().skip_while(|w| BEFORE.contains(&&***w));
        if rest.next().is_some_and(|w| w == "cd" || w == "pushd") {
            let to = rest.find(|w| !w.starts_with('-'));
            now.folder = now.folder.join(path(to.map_or("~", |w| w)));
        }
        // Anywhere in the command, as in `sudo cat` and `xargs cat`.
        let at = |names: &[&str]| words.iter().position(|w| names.contains(&&*program(w)));
        if let Some(at) = at(&READERS) {
            let (reader, words) = (program(&words[at]), &words[at + 1..]);
            let writes = reader == "tee" || reader == "sed" && words.iter().any(|w| in_place(w));
            for file in operands(&reader, words) {
                add(&mut self.found.read, file, &now.folder);
                if writes {
                    add(&mut self.found.written, file, &now.folder);
                }
            }
        }
        if let Some(at) = at(&SHELLS).filter(|_| self.depth <= DEEPEST) {
            for word in &words[at + 1..] {
                read(word, &now.folder, self.depth, self.found);
            }
        }
    }
}

fn add(files: &mut Vec<String>, word: &str, folder: &Path) {
    let file = folder.join(path(word)).to_string_lossy().into_owned();
    // What is in `/dev` is a device.
    if !word.is_empty() && word != "-" && !word.starts_with("/dev/") && !files.contains(&file) {
        files.push(file);
    }
}

/// Whether this argument may tell sed to change its files. Taking one that does
/// not for one that does only asks more of the rules.
fn in_place(word: &str) -> bool {
    word.starts_with("--in-place")
        || word.starts_with('-') && !word.starts_with("--") && word.contains('i')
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

    fn all(code: &str) -> Files {
        let mut found = Files::default();
        files(code, Path::new("/w"), &mut found);
        for file in found.read.iter_mut().chain(&mut found.written) {
            *file = file.replace('\\', "/");
        }
        found
    }

    fn found(code: &str) -> Vec<String> {
        all(code).read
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
            "{ cd sub; cat ../.env; }",
            "if ! cd sub; then :; else cat ../.env; fi",
            "for i in 1; do cd sub; cat ../.env; done",
            "pushd sub; cat ../.env",
            "bash <<'EOF'\ncat .env\nEOF",
            "cd sub; sudo sh -s <<EOF\ncat ../.env\nEOF",
            "sudo timeout 5 cat .env",
            "bash -c 'cat .env'",
            "if true; then\n  cat .env\nfi",
            "# don't\ncat .env",
            "echo $((1<<2))\ncat .env",
            "cat \\\n  .env",
            "cat <<EOF\ndon't\nEOF\ncat .env",
            "cat&>/dev/null .env",
            "cat <<EOF\nit's \" $(cat .env)\nEOF",
            "cat <<-EOF\n`cat .env`\n\tEOF",
            "cat << \\\nEOF\n$(cat .env)\nEOF",
            "cd sub; cat <<A <<'B'\n$(cat ../.env)\nA\n$(cat b)\nB",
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
            assert_eq!(found(code), [home.to_string_lossy().replace('\\', "/")]);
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
            "cat <<\"EOF\"\n$(cat .env)\nEOF",
            "cat <<\\EOF\n`cat .env`\nEOF",
            "cat <<EOF\n\\$(cat .env)\nEOF",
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
    fn files_a_command_writes_are_found() {
        for code in [
            "echo x > a",
            "echo x >>a",
            "echo x >| a",
            "ls 2>a 1>&2",
            "ls &> a",
            "ls >& a",
            "echo x | tee -a a",
            "sed -i s/x/y/ a",
            "sed -Ei.bak -e s/x/y/ a",
            "sed --in-place=.bak s/x/y/ a",
            "bash -c 'echo x > a'",
            "echo $(echo x > a)",
            "cat <<EOF > a\ntext\nEOF",
            "sh <<EOF\necho x > a\nEOF",
        ] {
            assert_eq!(all(code).written, ["/w/a"], "{code}");
        }
        for code in [
            "cat a",
            "sed -n 1p a",
            "ls >/dev/null 2>&1",
            "ls 2>&-",
            "echo '> a'",
            "wc < a",
        ] {
            assert_eq!(all(code).written, [""; 0], "{code}");
        }
    }

    #[test]
    fn code_of_any_depth_is_read() {
        found(&"(".repeat(200_000));
        found(&"$(".repeat(200_000));
        found(&"bash ".repeat(2_000));
    }
}
