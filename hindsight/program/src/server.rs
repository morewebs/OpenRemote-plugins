//! The memory server on this computer: started, watched and stopped by a
//! thread of its own, in a folder every install of the plugin shares.
//!
//! Several of this plugin's programs can use one server (one per install), and
//! it can outlive them all. So what is running is written in `server.json`,
//! whoever starts or stops it holds `work.lock`, and whoever uses it holds
//! `users.lock` with the others: the last one out stops it.

use std::fs::{self, File, TryLockError};
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::client::{encode_segment, Server};
use crate::fetch::hex;
use crate::files;
use crate::install::{self, remove_dir, Engine};
use crate::processes::{self, last_words, Process};
use crate::status::{Board, State as Mood, Status};

const TICK: Duration = Duration::from_secs(5);
/// The first start makes a database and loads the models: minutes on a slow
/// computer.
const START_LIMIT: Duration = Duration::from_secs(10 * 60);
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// The same while it starts, when something else may be asked of us meanwhile.
const START_ANSWER: Duration = Duration::from_secs(2);
/// Looks in a row a server that was ready may leave unanswered while it is busy.
const MISSES: u32 = 8;
/// Stops in this time that are too many to go on starting it.
const CRASHES: usize = 5;
const CRASH_TIME: Duration = Duration::from_secs(10 * 60);
/// What stopping gets when nobody waits for it.
const STOP_WAIT: Duration = Duration::from_secs(15);
/// The ports people expect a Hindsight or a Postgres of their own on.
const NOT_OURS: [u16; 2] = [8888, 5432];

/// How the settings want the server.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Wanted {
    provider: String,
    model: Option<String>,
    model_url: Option<String>,
    #[serde(skip)]
    model_key: Option<String>,
    pub keep_running: bool,
}

impl Wanted {
    pub fn read(values: &Value) -> Self {
        let text = |key: &str| {
            let value = values[key].as_str().map(str::trim);
            value.filter(|v| !v.is_empty()).map(str::to_string)
        };
        let provider = text("model").unwrap_or_else(|| "none".into());
        // A key or an address left from another choice is not handed on.
        let own_address = ["ollama", "lmstudio", "openai"].contains(&provider.as_str());
        let mut wanted = Wanted {
            model: text("model_name").filter(|_| provider != "none"),
            model_url: text("model_url").filter(|_| own_address),
            model_key: None,
            keep_running: values["keep_running"].as_bool().unwrap_or(false),
            provider,
        };
        if wanted.takes_key() {
            wanted.model_key = text("model_key");
        }
        wanted
    }

    /// Without a model text is kept as it is and `reflect` has no answers.
    pub fn has_model(&self) -> bool {
        self.provider != "none"
    }

    fn takes_key(&self) -> bool {
        ["openai", "anthropic", "gemini", "openrouter"].contains(&self.provider.as_str())
    }

    /// Tells one set of settings from another without giving the key away.
    fn fingerprint(&self, engine: &Engine) -> String {
        let mut hash = Sha256::new();
        // Leaving RMA's process group can only be done at the start.
        let stays = cfg!(windows) && self.keep_running;
        let settings = json!([
            engine.version,
            self.provider,
            self.model,
            self.model_url,
            self.model_key,
            stays
        ]);
        hash.update(settings.to_string());
        hex(&hash.finalize())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    Install,
    Repair,
    Restart,
    DeleteMemory,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    Exit,
    Disabled,
    Updated,
    Removed,
}

#[derive(Clone, Copy)]
pub struct Leaving {
    pub reason: Reason,
    pub delete_data: bool,
    pub until: Instant,
}

/// What the rest of the plugin has to hear.
pub enum Event {
    /// The server became ready, or is no longer.
    Changed,
    /// Everything the server with this id remembered is gone.
    Forgotten(String),
}

#[derive(Default)]
struct State {
    shared: Option<PathBuf>,
    wanted: Option<Wanted>,
    request: Option<Request>,
    installing: bool,
    cancelled: bool,
    leaving: Option<Leaving>,
    left: bool,
    /// Looks at once instead of at the next tick.
    stir: bool,
    id: Option<String>,
    ready: Option<Server>,
}

#[derive(Default)]
pub struct Local {
    state: Mutex<State>,
    changed: Condvar,
}

impl Local {
    pub fn open(&self, shared: Option<PathBuf>) {
        self.lock().shared = shared;
    }

    fn stir(&self) {
        self.lock().stir = true;
        self.changed.notify_all();
    }

    /// None when the memory is kept somewhere else.
    pub fn want(&self, wanted: Option<Wanted>) {
        let mut state = self.lock();
        state.wanted = wanted;
        state.stir = true;
        self.changed.notify_all();
    }

    /// The server, while it is ready.
    pub fn server(&self) -> Option<Server> {
        self.lock().ready.clone()
    }

    /// Names the server in the queue, also before it is installed and whatever
    /// port it has.
    pub fn id(&self) -> Option<String> {
        let mut state = self.lock();
        if state.id.is_none() {
            let kept = Kept::load(state.shared.as_deref()?);
            state.id = kept
                .inspect_err(|why| eprintln!("{why}"))
                .ok()
                .map(|k| k.id);
        }
        state.id.clone()
    }

    /// Answers at once; how it goes is told by the status.
    pub fn ask(&self, request: Request) -> Result<String, String> {
        let mut state = self.lock();
        let shared = state.shared.clone().filter(|_| state.wanted.is_some());
        let shared = shared.ok_or("Choose This computer as the server first.")?;
        if state.installing {
            return Err("It is being installed. Wait for that, or cancel it.".into());
        }
        let used = Kept::load(&shared)?.version;
        let engine = Engine::installed(&shared, used.as_deref());
        let message = match (request, engine) {
            (Request::Install, Some(engine)) if !engine.is_outdated() => {
                return Ok(format!(
                    "Hindsight {} is already installed.",
                    engine.version
                ));
            }
            (Request::Install | Request::Repair, _) => "The installation has begun.",
            (Request::Restart, _) => "The server is starting again.",
            (Request::DeleteMemory, _) => "The memory on this computer is being deleted.",
        };
        state.request = Some(request);
        state.cancelled = false;
        self.changed.notify_all();
        Ok(message.into())
    }

    pub fn cancel(&self) -> Result<String, String> {
        let mut state = self.lock();
        if !state.installing {
            return Err("Nothing is being installed.".into());
        }
        state.cancelled = true;
        Ok("The installation is being cancelled.".into())
    }

    /// Lets go of the server, and stops it unless it is to go on. Comes back
    /// when that is done or the time is up.
    pub fn leave(&self, leaving: Leaving) {
        let mut state = self.lock();
        state.leaving = Some(leaving);
        self.changed.notify_all();
        let wait = leaving.until.saturating_duration_since(Instant::now());
        let _ = self
            .changed
            .wait_timeout_while(state, wait, |state| !state.left);
    }

    /// Looks after the server until `leave`.
    pub fn work(&self, board: &Board, tell: &dyn Fn(Event)) {
        let mut keeper = Keeper {
            local: self,
            board,
            tell,
            wanted: None,
            settings_changed: false,
            using: None,
            child: None,
            seen: None,
            misses: 0,
            crashes: Vec::new(),
            next_try: Instant::now(),
            gave_up: None,
            not_installed: None,
            note: None,
            problem: None,
        };
        loop {
            let wait = keeper.next_try.saturating_duration_since(Instant::now());
            let wait = if wait.is_zero() { TICK } else { wait.min(TICK) };
            let state = self.lock();
            let calm = |s: &mut State| s.leaving.is_none() && s.request.is_none() && !s.stir;
            let woken = self.changed.wait_timeout_while(state, wait, calm);
            let mut state = woken.unwrap_or_else(PoisonError::into_inner).0;
            state.stir = false;
            let (leaving, request) = (state.leaving, state.request.take());
            let (shared, wanted) = (state.shared.clone(), state.wanted.clone());
            drop(state);
            if let Some(leaving) = leaving {
                if let Some(shared) = &shared {
                    keeper.leave(shared, leaving);
                }
                self.lock().left = true;
                self.changed.notify_all();
                return;
            }
            keeper.take_settings(wanted);
            match (&shared, keeper.wanted.clone()) {
                (Some(shared), Some(wanted)) => {
                    let done = match request {
                        Some(request) => keeper.perform(shared, request),
                        None => Ok(()),
                    };
                    let done = done.and_then(|()| keeper.tend(shared, &wanted));
                    keeper.say_problem(done.err());
                }
                (Some(shared), None) => keeper.let_go(shared),
                (None, Some(_)) => keeper.show(
                    Mood::Error,
                    "This RMA cannot run a memory server",
                    "Update RMA, or choose another server.",
                    &[],
                ),
                (None, None) => {}
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `server.json`: what the server is, for every program that uses it. Private,
/// since it holds the keys to the memory.
#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    v: u32,
    /// What queued saves are kept under. It never changes, the port can.
    id: String,
    key: String,
    password: String,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    database_port: u16,
    /// The version that last worked with the data.
    #[serde(default)]
    version: Option<String>,
    /// `~/.pg0`, where the database's own programs go, was not there before.
    #[serde(default)]
    made_pg0: bool,
    #[serde(default)]
    running: Option<Running>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Running {
    process: Process,
    config: String,
    /// It does not end with RMA.
    stays: bool,
}

impl Kept {
    fn path(shared: &Path) -> PathBuf {
        shared.join("server.json")
    }

    /// Made at the first look. One that can't be read is never replaced: the
    /// database can't be opened without its password.
    fn load(shared: &Path) -> Result<Self, String> {
        if let Some(kept) = Kept::read(shared)? {
            return Ok(kept);
        }
        let failed = |e: io::Error| format!("the server's folder can't be written: {e}");
        files::make_dir(shared).map_err(failed)?;
        let lock = open_lock(shared, "identity.lock").map_err(failed)?;
        lock.lock().map_err(failed)?;
        if let Some(kept) = Kept::read(shared)? {
            return Ok(kept);
        }
        let secret = || format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let kept = Kept {
            v: 1,
            id: Uuid::new_v4().to_string(),
            key: secret(),
            password: secret(),
            port: 0,
            database_port: 0,
            version: None,
            made_pg0: false,
            running: None,
        };
        kept.save(shared)?;
        Ok(kept)
    }

    fn read(shared: &Path) -> Result<Option<Self>, String> {
        match fs::read(Kept::path(shared)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("server.json can't be read: {e}")),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| format!("server.json is damaged: {e}")),
        }
    }

    fn save(&self, shared: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        files::write(&Kept::path(shared), &bytes)
            .map_err(|e| format!("server.json can't be written: {e}"))
    }

    fn server(&self) -> Server {
        Server {
            url: format!("http://127.0.0.1:{}", self.port),
            key: Some(self.key.clone()),
            known_as: Some(self.id.clone()),
        }
    }

    fn alive(&self) -> Option<&Running> {
        self.running.as_ref().filter(|r| r.process.is_alive())
    }

    /// Keeps the ports it had, so long as they are free.
    fn choose_ports(&mut self) -> io::Result<()> {
        let mut taken = Vec::new();
        for port in [&mut self.port, &mut self.database_port] {
            let held = match TcpListener::bind(("127.0.0.1", *port)) {
                Ok(held) if *port != 0 => held,
                _ => loop {
                    let held = TcpListener::bind(("127.0.0.1", 0))?;
                    if !NOT_OURS.contains(&held.local_addr()?.port()) {
                        break held;
                    }
                    // Held on to, so it is not given out again.
                    taken.push(held);
                },
            };
            *port = held.local_addr()?.port();
            taken.push(held);
        }
        Ok(())
    }
}

fn open_lock(shared: &Path, name: &str) -> io::Result<File> {
    let mut options = File::options();
    options.create(true).truncate(false).write(true);
    options.open(shared.join(name))
}

/// None while another program holds it.
fn try_exclusive(shared: &Path, name: &str) -> Option<File> {
    let file = open_lock(shared, name).ok()?;
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(e)) => {
            eprintln!("{name} can't be locked: {e}");
            None
        }
    }
}

fn data_dir(shared: &Path) -> PathBuf {
    shared.join("pg")
}

/// The database's name among the user's others in `~/.pg0`.
fn instance(shared: &Path) -> String {
    let hash = hex(&Sha256::digest(shared.to_string_lossy().as_bytes()));
    format!("rma-{}", &hash[..12])
}

fn pg0_home() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".pg0"))
}

struct Keeper<'a> {
    local: &'a Local,
    board: &'a Board,
    tell: &'a dyn Fn(Event),
    wanted: Option<Wanted>,
    /// Changed here by the user, so the server is restarted for it even if
    /// others use it.
    settings_changed: bool,
    /// `users.lock`, held with the others while we use the server.
    using: Option<File>,
    child: Option<Child>,
    /// The process that was ready when we last looked.
    seen: Option<Process>,
    misses: u32,
    crashes: Vec<Instant>,
    next_try: Instant,
    gave_up: Option<String>,
    not_installed: Option<String>,
    /// Something to say beside "ready".
    note: Option<String>,
    /// What went wrong at the last look, so it is logged once.
    problem: Option<String>,
}

impl Keeper<'_> {
    fn show(&self, mood: Mood, title: &str, detail: &str, actions: &'static [&'static str]) {
        self.tell_board(Status::new(mood, title, detail).actions(actions));
    }

    /// Another server speaks for itself once the user has chosen it.
    fn tell_board(&self, status: Status) {
        if self.local.lock().wanted.is_some() {
            self.board.show(status);
        }
    }

    fn say_problem(&mut self, problem: Option<String>) {
        if let Some(why) = &problem {
            if self.problem != problem {
                eprintln!("the memory server: {why}");
            }
            self.show(
                Mood::Error,
                "The memory server has a problem",
                why,
                &["restart"],
            );
        }
        self.problem = problem;
    }

    fn set_ready(&self, server: Option<Server>) {
        let mut state = self.local.lock();
        if state.ready != server {
            state.ready = server;
            drop(state);
            (self.tell)(Event::Changed);
        }
    }

    fn take_settings(&mut self, wanted: Option<Wanted>) {
        if self.wanted == wanted {
            return;
        }
        // The first ones after a start are not a change.
        self.settings_changed = self.wanted.is_some() && wanted.is_some();
        self.wanted = wanted;
        self.forgive();
    }

    fn forgive(&mut self) {
        self.crashes.clear();
        self.gave_up = None;
        self.next_try = Instant::now();
    }

    /// Something else has to be done first.
    fn interrupted(&self) -> bool {
        let state = self.local.lock();
        state.leaving.is_some() || state.request.is_some() || state.wanted != self.wanted
    }

    /// Nobody else uses the server for as long as this is kept. We don't
    /// either: `join` comes after it.
    fn alone(&mut self, shared: &Path) -> Option<File> {
        self.using = None;
        try_exclusive(shared, "users.lock")
    }

    fn join(&mut self, shared: &Path) -> Result<(), String> {
        if self.using.is_none() {
            let failed = |e: io::Error| format!("the server's folder can't be locked: {e}");
            let file = open_lock(shared, "users.lock").map_err(failed)?;
            file.lock_shared().map_err(failed)?;
            self.using = Some(file);
        }
        Ok(())
    }

    /// The memory is kept elsewhere now.
    fn let_go(&mut self, shared: &Path) {
        if self.using.is_none() {
            return;
        }
        self.set_ready(None);
        if let Some(_alone) = self.alone(shared) {
            if let Err(why) = self.stop(shared, STOP_WAIT) {
                eprintln!("the memory server was not stopped: {why}");
            }
        }
    }

    fn leave(&mut self, shared: &Path, leaving: Leaving) {
        let used = self.using.is_some();
        let ours = match leaving.reason {
            Reason::Updated => return,
            // Off or removed can be told to a program that was started for it.
            Reason::Disabled | Reason::Removed => used || self.local.lock().wanted.is_some(),
            Reason::Exit => used,
        };
        let forget = leaving.reason == Reason::Removed && leaving.delete_data;
        if (!ours && !forget) || !Kept::path(shared).is_file() {
            return;
        }
        let keep = self.wanted.as_ref().is_some_and(|w| w.keep_running);
        if leaving.reason == Reason::Exit && keep {
            let kept = Kept::load(shared).ok();
            // One that ends with RMA anyway is better stopped in good order.
            if kept.is_some_and(|k| k.running.is_some_and(|r| r.stays)) {
                return;
            }
        }
        let Some(_alone) = self.alone(shared) else {
            return;
        };
        let left = leaving.until.saturating_duration_since(Instant::now());
        if let Err(why) = self.stop(shared, left) {
            eprintln!("the memory server was not stopped: {why}");
        }
        if forget {
            self.forget_database_programs(shared);
        }
    }

    /// Takes the database's entry out of `~/.pg0`, and that folder too when it
    /// came with us and holds nobody else's. The data itself is RMA's to
    /// delete: another install may still need it.
    fn forget_database_programs(&self, shared: &Path) {
        let Some(home) = pg0_home() else { return };
        let _ = remove_dir(&home.join("instances").join(instance(shared)));
        let others = fs::read_dir(home.join("instances")).map(|mut dir| dir.next().is_some());
        let ours = Kept::load(shared).is_ok_and(|kept| kept.made_pg0);
        if ours && !others.unwrap_or(false) {
            let _ = remove_dir(&home);
        }
    }

    fn perform(&mut self, shared: &Path, request: Request) -> Result<(), String> {
        self.forgive();
        files::make_dir(shared).map_err(|e| format!("the server's folder can't be made: {e}"))?;
        match request {
            Request::Install => self.install(shared),
            Request::Repair => {
                self.halt(shared)?;
                self.install(shared)
            }
            Request::Restart => self.halt(shared),
            Request::DeleteMemory => self.delete_memory(shared),
        }
    }

    fn halt(&mut self, shared: &Path) -> Result<(), String> {
        self.set_ready(None);
        self.stop(shared, STOP_WAIT)
    }

    fn install(&mut self, shared: &Path) -> Result<(), String> {
        let Some(_working) = try_exclusive(shared, "work.lock") else {
            return Err(
                "another project's Hindsight is working on it, try again in a while".into(),
            );
        };
        self.not_installed = None;
        self.note = None;
        self.local.lock().installing = true;
        let tell = |what: &str, part: f64| {
            let status = Status::new(Mood::Working, "Installing the memory server", what);
            self.tell_board(status.progress(part).actions(&["cancel"]));
        };
        let go_on = || {
            let state = self.local.lock();
            !state.cancelled && state.leaving.is_none() && state.wanted.is_some()
        };
        let done = install::install(shared, &tell, &go_on);
        let mut state = self.local.lock();
        state.installing = false;
        let cancelled = std::mem::take(&mut state.cancelled);
        drop(state);
        match done {
            Ok(()) => self.settings_changed = true,
            Err(_) if cancelled => {}
            Err(why) => {
                eprintln!("the memory server was not installed: {why}");
                self.not_installed = Some(why);
            }
        }
        Ok(())
    }

    fn delete_memory(&mut self, shared: &Path) -> Result<(), String> {
        self.show(Mood::Working, "Deleting the memory", "", &[]);
        self.halt(shared)?;
        let Some(_working) = try_exclusive(shared, "work.lock") else {
            return Err(
                "another project's Hindsight is working on it, try again in a while".into(),
            );
        };
        let kept = Kept::load(shared)?;
        if let Some(engine) = Engine::installed(shared, kept.version.as_deref()) {
            let name = instance(shared);
            let drop = ["drop", "--force", "--name", &name];
            // One that never started is not known there. The data goes below.
            if let Err(why) = self.pg0(shared, &engine, &drop, STOP_WAIT) {
                eprintln!("the database's entry was not removed: {why}");
            }
        }
        let failed = |e: io::Error| format!("the memory can't be deleted: {e}");
        remove_dir(&data_dir(shared)).map_err(failed)?;
        for copy in backups(shared) {
            remove_dir(&copy).map_err(failed)?;
        }
        (self.tell)(Event::Forgotten(kept.id));
        Ok(())
    }

    /// One look at how things are, and one step toward how they should be.
    fn tend(&mut self, shared: &Path, wanted: &Wanted) -> Result<(), String> {
        if wanted.takes_key() && wanted.model_key.is_none() {
            self.let_go(shared);
            let detail = "Add the key of the language model, or choose another model.";
            self.show(Mood::NeedsSetup, "The model needs an API key", detail, &[]);
            return Ok(());
        }
        let kept = Kept::load(shared)?;
        let Some(engine) = Engine::installed(shared, kept.version.as_deref()) else {
            self.set_ready(None);
            self.say_not_installed(shared);
            return Ok(());
        };
        self.join(shared)?;
        let config = wanted.fingerprint(&engine);
        let Some(running) = kept.alive().cloned() else {
            self.set_ready(None);
            let known = kept.running.as_ref().map(|r| r.process);
            if known.is_some() && self.seen == known {
                self.seen = None;
                self.crashed(last_words(&shared.join("server.log")));
            }
            return self.start(shared, &engine, wanted);
        };
        let server = kept.server();
        let known = self.seen == Some(running.process);
        if server.is_healthy(ANSWER_WAIT) && (known || server.check(ANSWER_WAIT).is_ok()) {
            self.misses = 0;
            self.seen = Some(running.process);
            if running.config != config {
                let ours = self.settings_changed || self.alone(shared).is_some();
                self.join(shared)?;
                if ours {
                    self.settings_changed = false;
                    self.halt(shared)?;
                    return self.start(shared, &engine, wanted);
                }
            }
            self.settings_changed = false;
            self.set_ready(Some(server));
            self.say_ready(&engine, wanted, &running);
            return Ok(());
        }
        let age = (crate::queue::now_ms() / 1_000).saturating_sub(running.process.started);
        if !known && age < START_LIMIT.as_secs() {
            // Another program of ours is starting it.
            self.set_ready(None);
            self.say_starting(&kept);
            return Ok(());
        }
        self.misses += 1;
        if self.misses >= MISSES {
            self.misses = 0;
            self.seen = None;
            self.halt(shared)?;
            self.crashed("it stopped answering".into());
        }
        Ok(())
    }

    fn say_not_installed(&self, shared: &Path) {
        let root = install::is_root(shared)
            .then(|| "Its database refuses to run as root. Run RMA as another user.".to_string());
        if let Some(why) = install::unsupported().or(root) {
            let detail = format!("{why} Use Hindsight Cloud, or a server on another computer.");
            let title = "This computer cannot run the memory server";
            return self.show(Mood::Error, title, &detail, &[]);
        }
        match &self.not_installed {
            Some(why) => self.show(
                Mood::Error,
                "The memory server was not installed",
                why,
                &["install"],
            ),
            None => {
                let detail = "It takes about 2 GB of disk space. Until it is there, conversations wait on this computer.";
                self.show(
                    Mood::NeedsSetup,
                    "The memory server is not installed",
                    detail,
                    &["install"],
                );
            }
        }
    }

    fn say_starting(&self, kept: &Kept) {
        let detail = match kept.version {
            Some(_) => "This takes up to a minute.",
            None => "The first start takes a few minutes.",
        };
        self.show(Mood::Working, "Starting the memory server", detail, &[]);
    }

    fn say_ready(&self, engine: &Engine, wanted: &Wanted, running: &Running) {
        let mut detail = match &self.note {
            Some(note) => note.clone(),
            None if wanted.has_model() => "Memory is kept on this computer.".to_string(),
            None => "Memory is kept on this computer, word for word. Choose a language model to have facts drawn from it.".into(),
        };
        if wanted.keep_running && !running.stays {
            detail.push_str(" It cannot go on when RMA closes: this system does not allow it.");
        }
        let newer = engine.is_outdated();
        if newer && self.note.is_none() {
            detail.push_str(&format!(" Version {} can be installed.", install::VERSION));
        }
        let actions: &[&str] = if newer { &["install"] } else { &[] };
        self.show(Mood::Ready, "The memory server is ready", &detail, actions);
    }

    fn crashed(&mut self, why: String) {
        let now = Instant::now();
        self.crashes
            .retain(|at| now.duration_since(*at) < CRASH_TIME);
        self.crashes.push(now);
        let count = self.crashes.len();
        eprintln!("the memory server stopped ({count}): {why}");
        self.next_try = now + Duration::from_secs((1 << (count - 1).min(6)).min(60));
        if count >= CRASHES {
            self.gave_up = Some(why);
        }
    }

    fn start(&mut self, shared: &Path, engine: &Engine, wanted: &Wanted) -> Result<(), String> {
        if let Some(why) = &self.gave_up {
            self.show(
                Mood::Error,
                "The memory server keeps stopping",
                why,
                &["restart", "repair"],
            );
            return Ok(());
        }
        if Instant::now() < self.next_try {
            self.show(Mood::Working, "Starting the memory server again", "", &[]);
            return Ok(());
        }
        let Some(_working) = try_exclusive(shared, "work.lock") else {
            self.show(
                Mood::Working,
                "Waiting for another project's Hindsight",
                "",
                &[],
            );
            return Ok(());
        };
        let mut kept = Kept::load(shared)?;
        if kept.alive().is_some() {
            // Started by another one since we looked.
            return Ok(());
        }
        self.say_starting(&kept);
        let old = kept.version.clone().filter(|v| *v != engine.version);
        let old = old.filter(|_| data_dir(shared).exists());
        let started = match &old {
            Some(version) => self
                .back_up(shared, engine, version)
                .and_then(|()| self.launch(shared, engine, wanted, &mut kept)),
            None => self.launch(shared, engine, wanted, &mut kept),
        };
        match (started, old) {
            (Ok(true), old) => {
                kept.version = Some(engine.version.clone());
                kept.save(shared)?;
                if let Some(old) = old {
                    // The copy goes too: it would outlive what is deleted later.
                    let copy = remove_dir(&backup(shared, &old));
                    let gone = copy.and_then(|()| Engine::at(shared, &old).remove());
                    if let Err(e) = gone {
                        eprintln!("the older server can't be removed: {e}");
                    }
                }
                self.local.stir();
            }
            (Ok(false), None) => {}
            // The next start begins the update again, from the copy.
            (Ok(false), Some(_)) => self.end(shared, &mut kept, STOP_WAIT)?,
            (Err(why), None) => {
                self.end(shared, &mut kept, STOP_WAIT)?;
                self.crashed(why);
            }
            (Err(why), Some(old)) => {
                self.end(shared, &mut kept, STOP_WAIT)?;
                if Engine::at(shared, &old).is_complete() {
                    self.go_back(shared, engine, &old)
                        .map_err(|e| format!("the older server can't be put back: {e}"))?;
                    eprintln!("the memory server was not updated: {why}");
                    self.note = Some(format!(
                        "The update to {} did not start, so {old} is used: {why}",
                        engine.version
                    ));
                    self.local.stir();
                } else {
                    self.crashed(why);
                }
            }
        }
        Ok(())
    }

    /// Copies the data before a newer server changes it. When there is a copy
    /// already an update was cut short, and what it left is replaced.
    fn back_up(&self, shared: &Path, engine: &Engine, version: &str) -> Result<(), String> {
        self.stop_database(shared, engine, STOP_WAIT)?;
        let failed = |e: io::Error| format!("the memory can't be copied before the update: {e}");
        let (data, copy) = (data_dir(shared), backup(shared, version));
        let part = shared.join("pg.part");
        remove_dir(&part).map_err(failed)?;
        let (from, to) = if copy.exists() {
            (&copy, &data)
        } else {
            (&data, &copy)
        };
        copy_dir(from, &part).map_err(failed)?;
        remove_dir(to).map_err(failed)?;
        fs::rename(&part, to).map_err(failed)
    }

    fn go_back(&self, shared: &Path, engine: &Engine, old: &str) -> io::Result<()> {
        engine.remove()?;
        let copy = backup(shared, old);
        if copy.exists() {
            remove_dir(&data_dir(shared))?;
            fs::rename(copy, data_dir(shared))?;
        }
        Ok(())
    }

    /// True once the server answers, false when something else came first; it
    /// then goes on starting.
    fn launch(
        &mut self,
        shared: &Path,
        engine: &Engine,
        wanted: &Wanted,
        kept: &mut Kept,
    ) -> Result<bool, String> {
        let failed = |e: io::Error| format!("it can't be started: {e}");
        // A database left by a crash holds its port and its data.
        if kept.version.is_some() {
            if let Err(why) = self.stop_database(shared, engine, STOP_WAIT) {
                eprintln!("the database of an earlier start: {why}");
            }
        } else if pg0_home().is_some_and(|home| !home.exists()) {
            kept.made_pg0 = true;
        }
        kept.choose_ports().map_err(failed)?;
        // It reads the first .env above the folder it runs in, which could be
        // the user's own; an empty one here is found before that.
        fs::write(shared.join(".env"), "").map_err(failed)?;
        let log = shared.join("server.log");
        let _ = fs::rename(&log, shared.join("server.log.1"));
        let out = File::create(&log).map_err(failed)?;
        let mut command = Command::new(engine.python());
        command
            .args(["-m", "hindsight_api.main", "--host", "127.0.0.1"])
            .args(["--port", &kept.port.to_string()])
            .args(["--no-access-log", "--log-level", "warning"])
            .current_dir(shared)
            .envs(environment(shared, kept, wanted))
            .stdin(Stdio::null())
            .stdout(out.try_clone().map_err(failed)?)
            .stderr(out);
        let (child, stays) =
            processes::start_apart(&mut command, wanted.keep_running).map_err(failed)?;
        let process = Process::of(&child);
        self.child = Some(child);
        let Some(process) = process else {
            return Err(self.last_words(shared));
        };
        kept.running = Some(Running {
            process,
            config: wanted.fingerprint(engine),
            stays,
        });
        kept.save(shared)?;
        let until = Instant::now() + START_LIMIT;
        loop {
            if self.has_ended() {
                return Err(self.last_words(shared));
            }
            let server = kept.server();
            if server.is_healthy(START_ANSWER) && server.check(START_ANSWER).is_ok() {
                self.seen = Some(process);
                return Ok(true);
            }
            if self.interrupted() {
                return Ok(false);
            }
            if Instant::now() > until {
                return Err("it did not get ready".into());
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// Reaps it as well, or it would look alive on Unix.
    fn has_ended(&mut self) -> bool {
        let ended = self
            .child
            .as_mut()
            .is_some_and(|child| !matches!(child.try_wait(), Ok(None)));
        if ended {
            self.child = None;
        }
        ended
    }

    fn last_words(&self, shared: &Path) -> String {
        last_words(&shared.join("server.log"))
    }

    /// Stops the server that is running, whoever started it.
    fn stop(&mut self, shared: &Path, wait: Duration) -> Result<(), String> {
        self.set_ready(None);
        if !Kept::path(shared).is_file() {
            return Ok(());
        }
        let Some(_working) = try_exclusive(shared, "work.lock") else {
            return Err("another project's Hindsight is working on it".into());
        };
        self.end(shared, &mut Kept::load(shared)?, wait)
    }

    fn end(&mut self, shared: &Path, kept: &mut Kept, wait: Duration) -> Result<(), String> {
        let until = Instant::now() + wait;
        let engine = Engine::installed(shared, kept.version.as_deref());
        if let Some(running) = kept.running.take() {
            // The database needs some of the time as well.
            if !running.process.end(wait.saturating_sub(wait / 3)) {
                return Err("it does not end".into());
            }
        }
        self.has_ended();
        kept.save(shared)?;
        let left = until.saturating_duration_since(Instant::now());
        match engine.filter(|_| data_dir(shared).exists()) {
            Some(engine) => self.stop_database(shared, &engine, left),
            None => Ok(()),
        }
    }

    fn stop_database(&self, shared: &Path, engine: &Engine, wait: Duration) -> Result<(), String> {
        let name = instance(shared);
        let seconds = wait.as_secs().max(1).to_string();
        let arguments = ["stop", "--name", &name, "--timeout", &seconds];
        let done = self.pg0(shared, engine, &arguments, wait + Duration::from_secs(1));
        // It may well have stopped with the server, which is no error. Postgres
        // takes this file away as the last thing it does.
        if data_dir(shared).join("postmaster.pid").exists() {
            done
        } else {
            Ok(())
        }
    }

    fn pg0(
        &self,
        shared: &Path,
        engine: &Engine,
        arguments: &[&str],
        limit: Duration,
    ) -> Result<(), String> {
        let mut command = Command::new(engine.pg0());
        command.args(arguments).current_dir(shared);
        processes::run(&mut command, &shared.join("pg0.log"), limit, &|| true)
    }
}

fn environment(shared: &Path, kept: &Kept, wanted: &Wanted) -> Vec<(&'static str, String)> {
    let path = |path: PathBuf| path.to_string_lossy().into_owned();
    let (embeddings, embeddings_dir) = install::embeddings(shared);
    let (reranker, reranker_dir) = install::reranker(shared);
    let database = format!(
        "pg0://hindsight:{}@{}:{}?data_dir={}",
        kept.password,
        instance(shared),
        kept.database_port,
        encode_segment(&path(data_dir(shared)))
    );
    let mut all = vec![
        ("HINDSIGHT_API_DATABASE_URL", database),
        (
            "HINDSIGHT_API_TENANT_EXTENSION",
            "hindsight_api.extensions.builtin.tenant:ApiKeyTenantExtension".into(),
        ),
        ("HINDSIGHT_API_TENANT_API_KEY", kept.key.clone()),
        ("HINDSIGHT_API_MCP_ENABLED", "false".into()),
        // It would ask the model something at every start.
        ("HINDSIGHT_API_SKIP_LLM_VERIFICATION", "true".into()),
        // What the Test model button asks.
        ("HINDSIGHT_API_ENABLE_BANK_LLM_HEALTH", "true".into()),
        // Work it had begun is taken up again only under the same name.
        ("HINDSIGHT_API_WORKER_ID", format!("rma-{}", kept.id)),
        ("HINDSIGHT_API_EMBEDDINGS_PROVIDER", "onnx".into()),
        ("HINDSIGHT_API_EMBEDDINGS_ONNX_MODEL_PATH", path(embeddings)),
        (
            "HINDSIGHT_API_EMBEDDINGS_ONNX_TOKENIZER_NAME_OR_PATH",
            path(embeddings_dir),
        ),
        ("HINDSIGHT_API_RERANKER_PROVIDER", "onnx".into()),
        ("HINDSIGHT_API_RERANKER_ONNX_MODEL_PATH", path(reranker)),
        (
            "HINDSIGHT_API_RERANKER_ONNX_TOKENIZER_NAME_OR_PATH",
            path(reranker_dir),
        ),
        ("HF_HUB_OFFLINE", "1".into()),
        ("PYTHONNOUSERSITE", "1".into()),
        ("PYTHONUTF8", "1".into()),
        ("HINDSIGHT_API_LLM_PROVIDER", wanted.provider.clone()),
    ];
    let optional = [
        ("HINDSIGHT_API_LLM_API_KEY", &wanted.model_key),
        ("HINDSIGHT_API_LLM_MODEL", &wanted.model),
        ("HINDSIGHT_API_LLM_BASE_URL", &wanted.model_url),
    ];
    for (name, value) in optional {
        all.extend(value.clone().map(|value| (name, value)));
    }
    all
}

const BACKUP: &str = "pg.before-";

fn backup(shared: &Path, version: &str) -> PathBuf {
    shared.join(format!("{BACKUP}{version}"))
}

fn backups(shared: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(shared).into_iter().flatten().flatten();
    let named = all.filter(|e| e.file_name().to_string_lossy().starts_with(BACKUP));
    named.map(|entry| entry.path()).collect()
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    files::make_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hss-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_server_keeps_its_identity_and_a_damaged_one_is_not_replaced() {
        let shared = folder("identity");
        let first = Kept::load(&shared).unwrap();
        let again = Kept::load(&shared).unwrap();
        assert_eq!((&first.id, &first.key), (&again.id, &again.key));
        assert_ne!(first.key, first.password);
        fs::write(Kept::path(&shared), "{").unwrap();
        assert!(Kept::load(&shared).err().unwrap().contains("damaged"));
        assert_eq!(fs::read(Kept::path(&shared)).unwrap(), b"{");
        fs::remove_dir_all(shared).unwrap();
    }

    #[test]
    fn a_port_is_kept_until_somebody_else_has_it() {
        let shared = folder("ports");
        let mut kept = Kept::load(&shared).unwrap();
        kept.choose_ports().unwrap();
        let (port, database) = (kept.port, kept.database_port);
        assert!(port != 0 && database != 0 && port != database);
        kept.choose_ports().unwrap();
        assert_eq!((kept.port, kept.database_port), (port, database));
        let _taken = TcpListener::bind(("127.0.0.1", port)).unwrap();
        kept.choose_ports().unwrap();
        assert_ne!(kept.port, port);
        assert_eq!(kept.database_port, database);
        fs::remove_dir_all(shared).unwrap();
    }

    #[test]
    fn the_server_is_closed_to_others_and_gets_only_what_the_model_needs() {
        let shared = folder("environment");
        let kept = Kept::load(&shared).unwrap();
        let of = |values: Value| environment(&shared, &kept, &Wanted::read(&values));
        let get = |all: &[(&str, String)], name: &str| {
            all.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone())
        };
        let left = json!({"model": "claude-code", "model_key": "sk-1", "model_url": "http://x"});
        let claude = of(left);
        assert_eq!(get(&claude, "HINDSIGHT_API_LLM_API_KEY"), None);
        assert_eq!(get(&claude, "HINDSIGHT_API_LLM_BASE_URL"), None);
        assert_eq!(
            get(&claude, "HINDSIGHT_API_TENANT_API_KEY"),
            Some(kept.key.clone())
        );
        let url = get(&claude, "HINDSIGHT_API_DATABASE_URL").unwrap();
        assert!(
            url.starts_with("pg0://hindsight:") && !url.contains('\\'),
            "{url}"
        );
        let openai = of(json!({"model": "openai", "model_key": "sk-1", "model_name": "m"}));
        assert_eq!(get(&openai, "HINDSIGHT_API_LLM_API_KEY").unwrap(), "sk-1");
        assert_eq!(get(&openai, "HINDSIGHT_API_LLM_MODEL").unwrap(), "m");
        let none = of(json!({}));
        assert_eq!(get(&none, "HINDSIGHT_API_LLM_PROVIDER").unwrap(), "none");
        fs::remove_dir_all(shared).unwrap();
    }

    #[test]
    fn a_changed_key_is_noticed_and_not_written_down() {
        let engine = Engine::at(Path::new("x"), "1");
        let of = |key: &str| Wanted::read(&json!({"model": "openai", "model_key": key}));
        assert_ne!(of("a").fingerprint(&engine), of("b").fingerprint(&engine));
        assert_eq!(of("a").fingerprint(&engine), of("a").fingerprint(&engine));
        assert!(!of("sk-secret").fingerprint(&engine).contains("sk-secret"));
    }

    #[test]
    fn the_last_one_out_is_alone() {
        let shared = folder("users");
        let user = |shared: &Path| {
            let file = open_lock(shared, "users.lock").unwrap();
            file.lock_shared().unwrap();
            file
        };
        let (one, two) = (user(&shared), user(&shared));
        assert!(try_exclusive(&shared, "users.lock").is_none());
        drop(one);
        assert!(try_exclusive(&shared, "users.lock").is_none());
        drop(two);
        assert!(try_exclusive(&shared, "users.lock").is_some());
        fs::remove_dir_all(shared).unwrap();
    }
}
