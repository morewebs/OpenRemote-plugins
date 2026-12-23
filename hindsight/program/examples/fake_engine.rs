//! Stands in for what the local server is made of, by the name it is copied
//! to: `uv`, which "installs" the others, `python`, which is the server, and
//! `pg0`, which runs its database. tests/local.rs uses it; every one of them
//! works in the plugin's shared folder and leaves its traces there.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;

fn main() {
    let me = std::env::current_exe().unwrap();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match me.file_stem().unwrap().to_str().unwrap() {
        "uv" => uv(&me, &arguments),
        "python" => server(&me, &arguments),
        "pg0" => pg0(&arguments),
        other => panic!("not a name of ours: {other}"),
    }
}

fn uv(me: &Path, arguments: &[String]) {
    assert_eq!(std::env::var("UV_NO_CONFIG").unwrap(), "1");
    match arguments[0].as_str() {
        "python" => assert_eq!(arguments[1], "install"),
        "venv" => {
            let env = Path::new(arguments.last().unwrap());
            for program in if cfg!(windows) {
                ["Scripts/python.exe", "Lib/site-packages/pg0/bin/pg0.exe"]
            } else {
                ["bin/python", "lib/python3.13/site-packages/pg0/bin/pg0"]
            } {
                let program = env.join(program);
                fs::create_dir_all(program.parent().unwrap()).unwrap();
                fs::copy(me, program).unwrap();
            }
        }
        "pip" => {
            assert!(arguments.iter().any(|a| a == "--require-hashes"));
            let list = fs::read_to_string(arguments.last().unwrap()).unwrap();
            assert!(list.contains("--hash=sha256:"));
        }
        other => panic!("uv {other}"),
    }
}

fn pg0(arguments: &[String]) {
    let mut calls = fs::File::options()
        .create(true)
        .append(true)
        .open("pg0-calls.log")
        .unwrap();
    writeln!(calls, "{}", arguments.join(" ")).unwrap();
    let _ = fs::remove_file("pg/postmaster.pid");
}

fn server(me: &Path, arguments: &[String]) {
    // The engine's folder is named after its version.
    let engine = me.ancestors().nth(3).unwrap().file_name().unwrap();
    let engine = engine.to_str().unwrap();
    fs::create_dir_all("pg").unwrap();
    fs::write("pg/postmaster.pid", "1").unwrap();
    if !Path::new("pg/made-by").exists() {
        fs::write("pg/made-by", engine).unwrap();
    }
    if Path::new(&format!("crash-{engine}")).exists() {
        fs::write("pg/made-by", "half changed").unwrap();
        eprintln!("boom: no memory left");
        std::process::exit(1);
    }
    let port = arguments.iter().position(|a| a == "--port").unwrap() + 1;
    let listener = TcpListener::bind(format!("127.0.0.1:{}", arguments[port])).unwrap();
    let key = std::env::var("HINDSIGHT_API_TENANT_API_KEY").unwrap();
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let (mut line, mut length, mut signed_in) = (String::new(), 0, false);
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            continue;
        }
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).unwrap();
            let header = header.trim().to_string();
            if header.is_empty() {
                break;
            }
            signed_in |= header.ends_with(&format!("Bearer {key}"));
            if let Some(size) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = size.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let mut status = "200 OK";
        let answer = if line.contains(" /health ") {
            r#"{"status": "healthy"}"#
        } else if !signed_in {
            status = "401 Unauthorized";
            r#"{"detail": "Invalid API key"}"#
        } else if line.contains("/banks?") {
            r#"{"banks": []}"#
        } else if line.contains("/health/llm") {
            r#"{"operations": [{"operation": "retain", "ok": false, "status": "auth_failed"}]}"#
        } else if line.contains("/memories/recall ") {
            r#"{"results": [{"text": "The user prefers tabs."}]}"#
        } else if line.starts_with("GET ") && line.contains("/operations/") {
            r#"{"status": "completed"}"#
        } else {
            let mut saved = fs::File::options()
                .create(true)
                .append(true)
                .open("pg/saved.log")
                .unwrap();
            writeln!(saved, "{}", String::from_utf8_lossy(&body)).unwrap();
            r#"{"success": true}"#
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        );
    }
}
