//! Private files that are either whole or not there.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

/// Makes the folder, for this user only. On Windows it takes the profile's
/// permissions, which already say so.
pub fn make_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// On disk once this returns; a crash in between leaves the old file, and
/// maybe a `.tmp`.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.tmp", std::process::id()));
    let beside = path.with_file_name(name);
    let written = write_new(&beside, bytes).and_then(|()| replace(&beside, path));
    if written.is_err() {
        let _ = fs::remove_file(&beside);
    }
    written
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn replace(from: &Path, to: &Path) -> io::Result<()> {
    let mut tries = 0;
    // A virus scanner can hold a new file for a moment on Windows.
    while let Err(e) = fs::rename(from, to) {
        tries += 1;
        if tries == 5 || !cfg!(windows) {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(20 * tries));
    }
    sync_dir(to.parent())
}

/// Gone is what was asked for, so an absent file is no error.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => sync_dir(path.parent()),
    }
}

fn sync_dir(dir: Option<&Path>) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = dir.filter(|dir| dir.is_dir()) {
        fs::File::open(dir)?.sync_all()?;
    }
    let _ = dir;
    Ok(())
}
