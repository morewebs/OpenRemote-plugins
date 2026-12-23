//! Puts a Hindsight server into the folder every install of the plugin shares:
//! uv, a Python of its own, the locked packages and two models. All of it is
//! pinned by hash, and nothing outside the folder is changed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use sysinfo::Disks;

use crate::fetch::{fetch, Pinned};
use crate::files;
use crate::processes::run;

/// The server this plugin installs. A version that brings another major
/// version of Postgres can't simply take over the old one's data (see
/// `Engine::start` in server.rs): that needs `hindsight-admin` backup and
/// restore first.
pub const VERSION: &str = "1.4.1";
/// uv holds the hash of each Python it can fetch.
const PYTHON: &str = "3.13.18";
/// See engine/requirements.in.
const PACKAGES: &str = include_str!("../engine/requirements.lock");

/// What must be free: the server takes about 2 GB, and as much again while its
/// packages are unpacked.
const SPACE: u64 = 5 * 1024 * 1024 * 1024;
/// What the models come to, for the progress bar.
const MODEL_BYTES: f64 = 687e6;

const UV: &str = "https://github.com/astral-sh/uv/releases/download/0.14.0";
const EMBEDDINGS: &str = "https://huggingface.co/intfloat/multilingual-e5-small/resolve/614241f622f53c4eeff9890bdc4f31cfecc418b3";
const RERANKER: &str = "https://huggingface.co/hindsight-ai/hs-rerank-1/resolve/6bc7caf42bfcd5873ed76309cd0785cb1f550f51";

/// Named after the revisions above, so another one gets a folder of its own.
const EMBEDDINGS_DIR: &str = "models/e5-small-614241f6";
const RERANKER_DIR: &str = "models/hs-rerank-1-6bc7caf4";

/// Where everything comes from.
#[derive(Deserialize)]
struct Sources {
    uv: Pinned,
    /// With the place of each in the shared folder.
    models: Vec<(String, Pinned)>,
}

impl Sources {
    fn pinned() -> Option<Self> {
        // Tests put files of their own in; a released program has no such way in.
        #[cfg(debug_assertions)]
        if let Ok(file) = std::env::var("HINDSIGHT_TEST_SOURCES") {
            return serde_json::from_slice(&fs::read(file).ok()?).ok();
        }
        // From the digests of the GitHub release and its .sha256 files.
        let (archive, sha256) = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => (
                "uv-x86_64-pc-windows-msvc.zip",
                "4599e5fcab7f4eb1c1524c2ead0a95f825971b5d32015cdc22477193b4b7e27f",
            ),
            ("macos", "aarch64") => (
                "uv-aarch64-apple-darwin.tar.gz",
                "9f29a3f22aff771cb5695eb5e3f77e359177e6d09ea0278b0aa3928ec6b63fb1",
            ),
            ("linux", "x86_64") => (
                "uv-x86_64-unknown-linux-gnu.tar.gz",
                "5ef099434875a9c9178db4c6d058b829f9b0619aaf9258ee38dec848acc216b9",
            ),
            ("linux", "aarch64") => (
                "uv-aarch64-unknown-linux-gnu.tar.gz",
                "8c02faed8eca1fba99194a9ee56c4795ff78d894bb28559cc2898257d7a88fef",
            ),
            _ => return None,
        };
        // From the repositories' file lists; the small files, which have no
        // SHA-256 there, were checked against their git ids.
        let models = [
            (
                EMBEDDINGS,
                EMBEDDINGS_DIR,
                "onnx/model.onnx",
                "ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665",
            ),
            (
                EMBEDDINGS,
                EMBEDDINGS_DIR,
                "tokenizer.json",
                "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
            ),
            (
                EMBEDDINGS,
                EMBEDDINGS_DIR,
                "sentencepiece.bpe.model",
                "cfc8146abe2a0488e9e2a0c56de7952f7c11ab059eca145a0a727afce0db2865",
            ),
            (
                EMBEDDINGS,
                EMBEDDINGS_DIR,
                "tokenizer_config.json",
                "a1d6bc8734a6f635dc158508bef000f8e2e5a759c7d92f984b2c86e5ff53425b",
            ),
            (
                EMBEDDINGS,
                EMBEDDINGS_DIR,
                "special_tokens_map.json",
                "d05497f1da52c5e09554c0cd874037a083e1dc1b9cfd48034d1c717f1afc07a7",
            ),
            (
                EMBEDDINGS,
                EMBEDDINGS_DIR,
                "config.json",
                "69137736cab8b8903a07fe8afaafdda25aac55415a12a55d1bffa9f581abf959",
            ),
            (
                RERANKER,
                RERANKER_DIR,
                "onnx/model.onnx",
                "c866580692c6bf274b11ca622db4329f4cbfd6f08f96af964badc31d748ef243",
            ),
            (
                RERANKER,
                RERANKER_DIR,
                "tokenizer.json",
                "609d8f4c067cd3950f88594c5a802616cea245823836ef5848ee4fc40aab5b6f",
            ),
            (
                RERANKER,
                RERANKER_DIR,
                "tokenizer_config.json",
                "57a9e0f1129870478cb711c8a0b3734f04a1b8467d54ffe71563c2a1c7cd4589",
            ),
            (
                RERANKER,
                RERANKER_DIR,
                "config.json",
                "e251098b9dd6498b2086bb1c21934a755cb41459001b80ffc19b9a6d9c030747",
            ),
        ];
        let models = models.map(|(from, dir, file, sha256)| {
            let pinned = Pinned {
                url: format!("{from}/{file}"),
                sha256: sha256.into(),
            };
            (format!("{dir}/{file}"), pinned)
        });
        Some(Sources {
            uv: Pinned {
                url: format!("{UV}/{archive}"),
                sha256: sha256.into(),
            },
            models: models.into(),
        })
    }
}

/// One installed version of the server.
#[derive(Clone, Debug, PartialEq)]
pub struct Engine {
    pub version: String,
    pub dir: PathBuf,
}

impl Engine {
    pub fn at(shared: &Path, version: &str) -> Self {
        Engine {
            version: version.into(),
            dir: shared.join(format!("engine-{version}")),
        }
    }

    /// The newest one that can run: this plugin's, or the one `used` before.
    pub fn installed(shared: &Path, used: Option<&str>) -> Option<Self> {
        let known = [Some(VERSION), used].into_iter().flatten();
        let known = known.map(|version| Engine::at(shared, version));
        known.filter(Engine::is_complete).max_by_key(Engine::number)
    }

    fn number(&self) -> Vec<u32> {
        numbers(&self.version)
    }

    /// This plugin comes with a newer one.
    pub fn is_outdated(&self) -> bool {
        self.number() < numbers(VERSION)
    }

    /// Written last, so half an install is never taken for a whole one.
    fn marker(&self) -> PathBuf {
        self.dir.join("complete")
    }

    pub fn is_complete(&self) -> bool {
        self.marker().is_file()
    }

    fn env(&self) -> PathBuf {
        self.dir.join("env")
    }

    pub fn python(&self) -> PathBuf {
        self.env().join(if cfg!(windows) {
            "Scripts/python.exe"
        } else {
            "bin/python"
        })
    }

    /// The tool that runs Postgres for the server.
    pub fn pg0(&self) -> PathBuf {
        self.env().join(if cfg!(windows) {
            "Lib/site-packages/pg0/bin/pg0.exe"
        } else {
            "lib/python3.13/site-packages/pg0/bin/pg0"
        })
    }

    pub fn remove(&self) -> io::Result<()> {
        // The marker first: what is left of it must not look whole.
        files::remove(&self.marker())?;
        remove_dir(&self.dir)
    }
}

/// Where the server finds its models: the file, and the folder of its tokenizer.
pub fn embeddings(shared: &Path) -> (PathBuf, PathBuf) {
    model(shared, EMBEDDINGS_DIR)
}

pub fn reranker(shared: &Path) -> (PathBuf, PathBuf) {
    model(shared, RERANKER_DIR)
}

fn model(shared: &Path, dir: &str) -> (PathBuf, PathBuf) {
    let dir = shared.join(dir);
    (dir.join("onnx/model.onnx"), dir)
}

pub fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Why the server can't run on this computer, if it can't.
pub fn unsupported() -> Option<String> {
    static WHY: OnceLock<Option<String>> = OnceLock::new();
    WHY.get_or_init(look_for_obstacle).clone()
}

fn look_for_obstacle() -> Option<String> {
    let says = |program: &str, argument: &str| {
        let out = Command::new(program).arg(argument).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    match std::env::consts::OS {
        "macos" if std::env::consts::ARCH != "aarch64" => {
            Some("Hindsight's packages are not made for Macs with an Intel processor.".into())
        }
        "macos" => {
            let version = says("/usr/bin/sw_vers", "-productVersion");
            let old = version.is_some_and(|v| older(&v, &[14]));
            old.then(|| "It needs macOS 14 or later.".into())
        }
        "linux" => {
            // Not there at all on a system without glibc, such as Alpine.
            let libc = says("getconf", "GNU_LIBC_VERSION").unwrap_or_default();
            let version = libc.strip_prefix("glibc ").unwrap_or("");
            older(version, &[2, 35]).then(|| {
                "It needs a Linux with glibc 2.35 or later (Ubuntu 22.04, Debian 12).".into()
            })
        }
        "windows" => None,
        _ => Some("It runs on Windows, macOS and Linux only.".into()),
    }
}

fn numbers(version: &str) -> Vec<u32> {
    let parts = version.split('.').map_while(|p| p.parse().ok());
    parts.collect()
}

fn older(version: &str, oldest: &[u32]) -> bool {
    numbers(version)[..] < *oldest
}

/// Postgres refuses to run as root.
pub fn is_root(shared: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(shared).is_ok_and(|folder| folder.uid() == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = shared;
        false
    }
}

fn free_space(folder: &Path) -> Option<u64> {
    let folder = folder.canonicalize().ok()?;
    let folder = PathBuf::from(folder.to_string_lossy().trim_start_matches(r"\\?\"));
    let disks = Disks::new_with_refreshed_list().ok()?;
    let within = disks.iter().filter(|d| folder.starts_with(d.mount_point()));
    let disk = within.max_by_key(|d| d.mount_point().components().count())?;
    Some(disk.available_space())
}

/// Installs this plugin's version next to any other. `tell` hears how far it
/// is, from 0 to 1. Whoever calls holds the shared folder's lock.
pub fn install(
    shared: &Path,
    tell: &dyn Fn(&str, f64),
    go_on: &dyn Fn() -> bool,
) -> Result<(), String> {
    let sources = Sources::pinned().ok_or("there is no server for this computer")?;
    if free_space(shared).is_some_and(|free| free < SPACE) {
        return Err("it needs 5 GB of free disk space while it installs".into());
    }
    let engine = Engine::at(shared, VERSION);
    let work = shared.join("installing");
    let disk = |e: io::Error| format!("the server's folder can't be written: {e}");
    engine.remove().map_err(disk)?;
    remove_dir(&work).map_err(disk)?;
    files::make_dir(&work).map_err(disk)?;
    let done = Install {
        shared,
        engine: &engine,
        work: &work,
        tell,
        go_on,
    }
    .run(&sources);
    // Unpacked packages are linked or copied from there, not used in place.
    let cleared = remove_dir(&work);
    if done.is_ok() {
        cleared.map_err(disk)?;
        files::write(&engine.marker(), VERSION.as_bytes()).map_err(disk)?;
    } else if let Err(e) = engine.remove() {
        eprintln!("a server that was not installed can't be removed: {e}");
    }
    done
}

struct Install<'a> {
    shared: &'a Path,
    engine: &'a Engine,
    work: &'a Path,
    tell: &'a dyn Fn(&str, f64),
    go_on: &'a dyn Fn() -> bool,
}

impl Install<'_> {
    fn run(&self, sources: &Sources) -> Result<(), String> {
        (self.tell)("Fetching the installer", 0.0);
        let uv = self.unpack_uv(&sources.uv)?;
        let env = self.engine.env();
        (self.tell)("Fetching Python", 0.03);
        self.uv(&uv, &["python", "install", PYTHON])?;
        self.uv(&uv, &["venv", "--python", PYTHON, &env.to_string_lossy()])?;

        (self.tell)(
            "Installing Python packages, which takes a few minutes",
            0.08,
        );
        let list = self.work.join("requirements.txt");
        fs::write(&list, PACKAGES).map_err(|e| format!("the package list: {e}"))?;
        let python = self.engine.python();
        self.uv(
            &uv,
            &[
                "pip",
                "sync",
                "--require-hashes",
                "--only-binary",
                ":all:",
                "--python",
                &python.to_string_lossy(),
                &list.to_string_lossy(),
            ],
        )?;

        let mut before = 0;
        for (place, pinned) in &sources.models {
            let mut last = 0;
            fetch(pinned, &self.shared.join(place), &mut |got| {
                last = got;
                let part = (before + got) as f64 / MODEL_BYTES;
                (self.tell)("Fetching the search models", 0.6 + 0.4 * part.min(1.0));
                (self.go_on)()
            })?;
            before += last;
        }
        Ok(())
    }

    fn unpack_uv(&self, pinned: &Pinned) -> Result<PathBuf, String> {
        let name = pinned.url.rsplit('/').next().unwrap_or("uv");
        let archive = self.work.join(name);
        fetch(pinned, &archive, &mut |_| (self.go_on)())?;
        // Windows' own tar opens a zip, another one on PATH may not.
        let tar = std::env::var_os("SystemRoot")
            .map(|root| Path::new(&root).join("System32/tar.exe"))
            .filter(|tar| cfg!(windows) && tar.is_file())
            .unwrap_or_else(|| "tar".into());
        let mut unpack = Command::new(tar);
        unpack.current_dir(self.work).arg("-xf").arg(name);
        if name.ends_with(".tar.gz") {
            unpack.arg("--strip-components=1");
        }
        self.tool(&mut unpack)?;
        Ok(self.work.join(if cfg!(windows) { "uv.exe" } else { "uv" }))
    }

    /// uv, kept to this folder and away from the user's own uv settings.
    fn uv(&self, uv: &Path, arguments: &[&str]) -> Result<(), String> {
        let mut command = Command::new(uv);
        command
            .args(arguments)
            .current_dir(self.work)
            .env("UV_NO_CONFIG", "1")
            .env("UV_NO_PROGRESS", "1")
            .env("UV_SYSTEM_CERTS", "1")
            .env("UV_CACHE_DIR", self.work.join("cache"))
            .env("UV_PYTHON_INSTALL_DIR", self.engine.dir.join("python"))
            .env("UV_PYTHON_PREFERENCE", "only-managed")
            .env("UV_PYTHON_INSTALL_BIN", "0")
            .env("UV_PYTHON_INSTALL_REGISTRY", "0");
        self.tool(&mut command)
    }

    fn tool(&self, command: &mut Command) -> Result<(), String> {
        let said = self.work.join("tool.log");
        run(command, &said, Duration::from_secs(60 * 60), self.go_on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_system_that_is_too_old_is_told_apart() {
        assert!(older("2.31", &[2, 35]));
        assert!(older("", &[2, 35]));
        assert!(!older("2.35", &[2, 35]));
        assert!(!older("2.41", &[2, 35]));
        assert!(older("13.6.1", &[14]));
        assert!(!older("15.1", &[14]));
    }

    #[test]
    fn every_package_is_pinned_by_hash_and_made_for_the_pinned_version() {
        let named: Vec<&str> = PACKAGES
            .lines()
            .filter(|l| !l.starts_with([' ', '#']) && !l.is_empty())
            .collect();
        assert!(named.len() > 150);
        for package in &named {
            assert!(
                package.contains("==") && package.ends_with('\\'),
                "{package}"
            );
        }
        assert!(named.contains(&format!("hindsight-api-slim=={VERSION} \\").as_str()));
        let asked = include_str!("../engine/requirements.in");
        assert!(asked.contains(&format!(
            "hindsight-api-slim[embedded-db,local-onnx]=={VERSION}\n"
        )));
    }

    #[test]
    fn only_a_whole_install_is_used() {
        let shared = std::env::temp_dir().join(format!("hsi-{}", std::process::id()));
        let (new, old) = (Engine::at(&shared, VERSION), Engine::at(&shared, "1.0.0"));
        fs::create_dir_all(&new.dir).unwrap();
        fs::create_dir_all(&old.dir).unwrap();
        assert_eq!(Engine::installed(&shared, Some("1.0.0")), None);
        fs::write(old.marker(), "").unwrap();
        assert_eq!(Engine::installed(&shared, None), None);
        assert_eq!(Engine::installed(&shared, Some("1.0.0")).unwrap(), old);
        fs::write(new.marker(), "").unwrap();
        assert_eq!(Engine::installed(&shared, Some("1.0.0")).unwrap(), new);
        new.remove().unwrap();
        assert!(!new.dir.exists());
        fs::remove_dir_all(shared).unwrap();
    }
}
