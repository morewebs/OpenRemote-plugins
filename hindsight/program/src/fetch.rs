//! Fetches a pinned file: streamed to disk, checked against its SHA-256, and
//! only then put in its place.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig};

/// A connection that gives nothing for this long is given up.
const STALLED: Duration = Duration::from_secs(60);

/// A file somebody else publishes, and what it must be.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct Pinned {
    pub url: String,
    pub sha256: String,
}

/// `got` is told how many bytes have come and says whether to go on. A file
/// that is there already was checked when it was put there.
pub fn fetch(file: &Pinned, to: &Path, got: &mut dyn FnMut(u64) -> bool) -> Result<(), String> {
    if to.is_file() {
        return Ok(());
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let folder = to.parent().ok_or("no folder to put a download in")?;
    let kept = |e: std::io::Error| match e.kind() {
        ErrorKind::StorageFull => "the disk is full".to_string(),
        _ => format!("{name} could not be written: {e}"),
    };
    crate::files::make_dir(folder).map_err(kept)?;
    let part = folder.join(format!("{name}.part"));
    let done = stream(file, &name, &part, got, kept).and_then(|hash| {
        if hash != file.sha256 {
            return Err(format!(
                "{name} is not the file it should be, so it was thrown away"
            ));
        }
        fs::rename(&part, to).map_err(kept)
    });
    if done.is_err() {
        let _ = fs::remove_file(&part);
    }
    done
}

/// Writes the download to `part` and answers with its hash.
fn stream(
    file: &Pinned,
    name: &str,
    part: &Path,
    got: &mut dyn FnMut(u64) -> bool,
    kept: impl Fn(std::io::Error) -> String,
) -> Result<String, String> {
    let failed = |e: &dyn std::fmt::Display| format!("{name} could not be downloaded: {e}");
    // Unlike the calls to a memory server these go through the user's proxy:
    // they carry nothing of theirs.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(STALLED))
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into();
    let mut response = agent.get(&file.url).call().map_err(|e| failed(&e))?;
    let mut body = response.body_mut().as_reader();
    let mut out = File::create(part).map_err(&kept)?;
    let (mut hash, mut size, mut chunk) = (Sha256::new(), 0, vec![0; 256 * 1024]);
    loop {
        if !got(size) {
            return Err("cancelled".into());
        }
        let read = match body.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(failed(&e)),
        };
        hash.update(&chunk[..read]);
        out.write_all(&chunk[..read]).map_err(&kept)?;
        size += read as u64;
    }
    out.sync_all().map_err(&kept)?;
    Ok(hex(&hash.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::path::PathBuf;

    /// Serves `body` to everybody, saying it is `length` long.
    fn serve(body: &'static [u8], length: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n"
                );
                let _ = stream.write_all(body);
            }
        });
        url
    }

    fn folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hsf-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn pinned(url: String, body: &[u8]) -> Pinned {
        Pinned {
            url,
            sha256: hex(&Sha256::digest(body)),
        }
    }

    #[test]
    fn a_file_is_kept_only_when_it_is_the_pinned_one() {
        let to = folder("hash").join("model.onnx");
        let url = serve(b"something else", 14);
        let why = fetch(&pinned(url, b"the model"), &to, &mut |_| true).unwrap_err();
        assert!(why.contains("not the file it should be"), "{why}");
        assert_eq!(fs::read_dir(to.parent().unwrap()).unwrap().count(), 0);

        let good = pinned(serve(b"the model", 9), b"the model");
        fetch(&good, &to, &mut |_| true).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"the model");
        // Not fetched a second time.
        let gone = pinned("http://127.0.0.1:9/gone".into(), b"");
        fetch(&gone, &to, &mut |_| true).unwrap();
        fs::remove_dir_all(to.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_download_that_is_cut_short_or_cancelled_leaves_nothing() {
        let to = folder("cut").join("uv.zip");
        let half = pinned(serve(b"half", 400), b"half");
        assert!(fetch(&half, &to, &mut |_| true).is_err());
        let whole = pinned(serve(b"whole", 5), b"whole");
        assert_eq!(
            fetch(&whole, &to, &mut |got| got == 0).unwrap_err(),
            "cancelled"
        );
        assert_eq!(fs::read_dir(to.parent().unwrap()).unwrap().count(), 0);
        fs::remove_dir_all(to.parent().unwrap()).unwrap();
    }
}
