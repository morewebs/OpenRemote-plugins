//! OpenRemote harness driver for the Freebuff CLI.
//!
//! Its modes, all specified in `PROTOCOL.md`:
//!
//! * `--probe` prints one JSON line about the CLI on this machine and exits.
//! * `--catalog` opens Freebuff's model picker, writes `models.json` next to
//!   the driver, and prints the same JSON on one line.
//! * `--login`, `--status` and `--logout` sign an added account in and out, in
//!   the folder that `FREEBUFF_CONFIG_DIR` names.
//! * with no arguments it speaks protocol v1 on stdin and stdout: one JSON
//!   command per line in, one JSON event per line out, diagnostics on stderr.
//!
//! The Freebuff TUI needs a real terminal, so the session runs it in a 140x45
//! ConPTY and types prompts into it; the events come from the chat store
//! Freebuff writes, never from scraping the screen.

mod account;
mod catalog;
mod chatdir;
mod keys;
mod logtail;
mod picker;
mod probe;
mod protocol;
mod ptyproc;
mod screen;
mod session;
mod transcript;

use std::io::Write;

const USAGE: &str = "\
freebuff-driver - OpenRemote harness driver for the Freebuff CLI

  freebuff-driver --probe     print one JSON line: available, version, signed_in, reason
  freebuff-driver --catalog   read Freebuff's model picker, write models.json, print one JSON line
  freebuff-driver --login     sign in to the account in FREEBUFF_CONFIG_DIR
  freebuff-driver --status    print one JSON line about it: signed_in, identity
  freebuff-driver --logout    sign it out
  freebuff-driver             speak driver protocol v1 on stdin and stdout
  freebuff-driver --help      this text

Exit codes: 0 ok, 1 the session or the account command failed, 2 bad arguments.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("--probe") => {
            // Always exactly one JSON line, always exit 0: an unavailable CLI
            // is an answer, not a driver failure.
            let report = probe::run();
            let mut stdout = std::io::stdout();
            let _ = writeln!(stdout, "{}", report.to_json());
            let _ = stdout.flush();
            0
        }
        Some("--catalog") => {
            // Same contract as `--probe`: one JSON line and exit 0, because an
            // unavailable CLI or an unreadable screen is still an answer the
            // console can show.
            catalog::run()
        }
        Some("--login") => exit_code(account::login()),
        Some("--status") => exit_code(account::status()),
        Some("--logout") => exit_code(account::logout()),
        Some("--help") | Some("-h") => {
            let _ = std::io::stdout().write_all(USAGE.as_bytes());
            0
        }
        Some(other) => {
            eprintln!("freebuff-driver: unknown argument {other:?}");
            eprintln!("{USAGE}");
            2
        }
        None => exit_code(session::run()),
    };
    std::process::exit(code);
}

fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("freebuff-driver: {reason}");
            1
        }
    }
}
