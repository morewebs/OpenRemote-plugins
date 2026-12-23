//! Everything the server still has to be told, on disk until it has been: turns
//! to save, saves to watch until the server has worked through them, and
//! documents to delete. One private file per job, sent in order within a chat.
//!
//! The files hold conversation text, like RMA's own transcripts. They never
//! hold the API key or the server's address, only an id made from it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::chats::{Chats, Place, Record, Turn};
use crate::client::{Failure, Outcome, Server};
use crate::files;

const VERSION: u32 = 1;
const CALL_WAIT: Duration = Duration::from_secs(30);

/// Limits for turns and watched saves; a deletion only has its age.
const MAX_JOBS: usize = 1_000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const DAY: u64 = 24 * 60 * 60 * 1_000;
const MAX_AGE: u64 = 14 * DAY;
const MAX_FORGET_AGE: u64 = 90 * DAY;

/// The pauses between tries, in seconds; the last one repeats.
const PAUSES: [u64; 9] = [1, 2, 4, 8, 16, 32, 60, 300, 900];
/// A server that refuses us is asked again this often, or when the settings
/// change.
const REFUSED: Duration = Duration::from_secs(60 * 60);
/// A turn the server keeps failing on must not hold up its chat for ever.
const MAX_FAILURES: u32 = 20;

/// When a save is first looked at again after the server took it.
const FIRST_LOOK: Duration = Duration::from_secs(5);
/// The pauses after having the server redo a save it failed, in seconds.
const REDO: [u64; 5] = [60, 600, 3_600, 6 * 3_600, 24 * 3_600];

/// A save that is being worked through when its document goes can bring it
/// back, so a deletion looks once more.
const LOOK_AGAIN: Duration = Duration::from_secs(10);
/// After this many looks (about an hour) a save still being worked through is
/// taken for one that a crashed server left behind.
const STRANDED: u32 = 14;

/// Turns saved again in one piece, at most.
const MAX_PIECE: usize = 100_000;

/// One save to send.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Put {
    /// Sending it again under the same id does not save it twice.
    operation: String,
    item: Value,
    /// Waits while saving conversations is turned off.
    #[serde(default)]
    automatic: bool,
}

/// A turn to save again once its document is gone.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    content: String,
    context: String,
    at: u64,
    #[serde(default)]
    automatic: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Forget {
    /// The turns taken back, while the rest still has to be cut out of the
    /// server's own copy because `kept` is not all of it.
    #[serde(default)]
    undone: Vec<String>,
    kept: Vec<Kept>,
    #[serde(default)]
    waits: u32,
}

/// First the document goes (`forget`), then the saves are sent (`puts`). A job
/// with `watch` only looks after a save the server took.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Job {
    v: u32,
    #[serde(flatten)]
    place: Place,
    /// None for a note an agent made: it belongs to the project.
    chat: Option<String>,
    queued_at: u64,
    #[serde(default)]
    failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    forget: Option<Forget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    puts: Vec<Put>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    watch: Option<String>,
}

impl Job {
    fn new(place: Place, chat: Option<&str>) -> Self {
        Job {
            v: VERSION,
            place,
            chat: chat.map(str::to_string),
            queued_at: now_ms(),
            failures: 0,
            forget: None,
            puts: Vec::new(),
            watch: None,
        }
    }

    fn watching(&self, operation: String) -> Self {
        Job {
            watch: Some(operation),
            ..Job::new(self.place.clone(), self.chat.as_deref())
        }
    }

    fn has(&self, operation: &str) -> bool {
        self.watch.as_deref() == Some(operation)
            || self.puts.iter().any(|put| put.operation == operation)
    }

    /// Jobs of one lane are done one at a time, in order. A save the server
    /// took holds nobody up: it keeps a document's saves in order itself.
    fn lane(&self, server: &str, seq: u64) -> String {
        match &self.chat {
            Some(chat) if self.watch.is_none() => {
                format!("{server}\n{}\n{chat}", self.place.bank)
            }
            _ => seq.to_string(),
        }
    }

    fn is_held(&self) -> bool {
        self.forget.is_none() && self.puts.first().is_some_and(|put| put.automatic)
    }

    fn expired(&self, now: u64) -> bool {
        let max = if self.forget.is_some() {
            MAX_FORGET_AGE
        } else {
            MAX_AGE
        };
        now.saturating_sub(self.queued_at) > max
    }

    /// Nothing is saved again after it.
    fn is_deletion(&self) -> bool {
        let forget = self.forget.as_ref();
        forget.is_some_and(|f| f.kept.is_empty() && f.undone.is_empty())
    }

    /// For the log, which never quotes a conversation.
    fn what(&self) -> &'static str {
        if self.forget.is_some() {
            "chat's memory not deleted"
        } else if self.watch.is_some() {
            "saved turn not checked"
        } else {
            "turn not saved"
        }
    }
}

struct Entry {
    job: Job,
    due: Instant,
    bytes: usize,
    path: Option<PathBuf>,
}

struct Pause {
    until: Instant,
    step: usize,
}

impl Pause {
    fn after(before: Option<&Pause>) -> Self {
        let step = before.map_or(0, |p| (p.step + 1).min(PAUSES.len() - 1));
        Pause {
            until: Instant::now() + Duration::from_secs(PAUSES[step]),
            step,
        }
    }

    fn seconds(&self) -> u64 {
        PAUSES[self.step]
    }
}

#[derive(Debug)]
enum Next {
    /// The server took the first of `puts`.
    Taken,
    Again(Duration),
    Finished,
}

#[derive(Default)]
struct State {
    dir: Option<PathBuf>,
    /// Held for life by the one program that sends what is in the folder.
    lock: Option<File>,
    open: bool,
    ours: bool,
    entries: BTreeMap<u64, Entry>,
    last: u64,
    /// Jobs being worked on, with their lanes.
    busy: HashMap<u64, String>,
    everything: Option<Pause>,
    lanes: HashMap<String, Pause>,
    /// The servers that ever took a save.
    accepted: BTreeSet<String>,
    server: Option<Server>,
    saving: bool,
    stopping: bool,
    tidied: Option<Instant>,
    chats: Chats,
}

#[derive(Default)]
pub struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

/// A closed turn on its way to the server.
pub struct Closed {
    pub chat: String,
    pub turn: Turn,
    /// When the turn closed, if RMA said so.
    pub timestamp: Option<u64>,
}

impl Queue {
    /// Without a folder everything is kept in memory only.
    pub fn open(&self, dir: Option<PathBuf>) {
        let mut state = self.lock();
        if let Some(dir) = &dir {
            state.chats = Chats::open(dir.join("chats"));
            let known = fs::read(dir.join("servers.json")).ok();
            state.accepted = known
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
        }
        state.dir = dir;
        state.open = true;
        state.claim();
        self.changed.notify_all();
    }

    /// Where saves go from now on (None: nowhere yet, and nothing counts as a
    /// failure), and whether conversations are saved. Ends every pause.
    pub fn aim(&self, server: Option<Server>, saving: bool) {
        let mut state = self.lock();
        state.server = server;
        state.saving = saving;
        state.end_pauses();
        self.changed.notify_all();
    }

    /// What is queued for this server never goes to another one, even when it
    /// has not taken anything yet: the user keeps it on this computer.
    pub fn keep_for(&self, server: &str) {
        self.lock().accept(server);
    }

    /// Whether this server ever took a save.
    pub fn knows(&self, server: &str) -> bool {
        self.lock().accepted.contains(server)
    }

    /// Everything a server remembered was deleted, so what is kept here of it
    /// goes as well.
    pub fn forget_server(&self, server: &str) -> io::Result<()> {
        let mut state = self.lock();
        let there = state.seqs(|_, job| job.place.server == server);
        state.remove_all(there);
        state.chats.forget_server(server)
    }

    /// The server answered something else, so it is there.
    pub fn reached(&self) {
        if self.lock().everything.take().is_some() {
            self.changed.notify_all();
        }
    }

    /// The bank a setting stood for when the chat's folder was last there.
    pub fn bank_of(&self, chat: &str, setting: &str) -> Option<String> {
        let record = self.lock().chats.load(chat).ok()??;
        record.banks.get(setting).cloned()
    }

    pub fn note_bank(&self, chat: &str, setting: &str, bank: &str, turn: u64) -> io::Result<()> {
        let mut state = self.lock();
        let known = state.chats.load(chat)?;
        let mut record = known.unwrap_or_else(|| Record::new(chat, turn));
        if record.banks.get(setting).map(String::as_str) == Some(bank) {
            return Ok(());
        }
        record.banks.insert(setting.into(), bank.into());
        state.chats.save(&record)
    }

    /// Ok once the turn is on disk. Safe to repeat.
    pub fn save_turn(&self, closed: &Closed) -> io::Result<()> {
        let mut state = self.lock();
        let turn = &closed.turn;
        let known = state.chats.load(&closed.chat)?;
        let mut record = known.unwrap_or_else(|| Record::new(&closed.chat, turn.turn));
        if record.turns.iter().any(|t| t.operation == turn.operation) {
            return Ok(());
        }
        if !state.entries.values().any(|e| e.job.has(&turn.operation)) {
            state.push(turn_job(closed))?;
            self.changed.notify_all();
        }
        record.add(turn.clone());
        state.chats.save(&record)
    }

    /// For a turn that could not be written down and will not be sent again by
    /// RMA: it is saved if this program lives long enough.
    pub fn save_turn_from_memory(&self, closed: &Closed) {
        let mut state = self.lock();
        if !state
            .entries
            .values()
            .any(|e| e.job.has(&closed.turn.operation))
        {
            state.hold(turn_job(closed));
            self.changed.notify_all();
        }
    }

    /// A note the server did not answer to, to be sent later.
    pub fn send_later(&self, place: Place, item: Value, operation: String) -> io::Result<()> {
        let mut job = Job::new(place, None);
        job.puts.push(Put {
            operation,
            item,
            automatic: false,
        });
        self.lock().push(job)?;
        self.changed.notify_all();
        Ok(())
    }

    /// Looks after a save the server took elsewhere.
    pub fn watch(&self, place: Place, operation: String) {
        let mut state = self.lock();
        state.accept(&place.server);
        let job = Job::new(place, None).watching(operation);
        if let Err(e) = state.push_due(job, FIRST_LOOK) {
            eprintln!("a saved note will not be checked: {e}");
        }
        self.changed.notify_all();
    }

    /// Drops what the chat still had to send and deletes its document wherever
    /// it was saved, and at `also`. Ok once that is on disk. Safe to repeat.
    pub fn delete_chat(&self, chat: &str, also: Option<Place>) -> io::Result<()> {
        let mut state = self.lock();
        let record = state.chats.load(chat)?;
        let mut places: Vec<Place> = Vec::new();
        for place in record.into_iter().flat_map(|r| r.places).chain(also) {
            if !places.contains(&place) {
                places.push(place);
            }
        }
        for place in &places {
            let mut job = Job::new(place.clone(), Some(chat));
            job.forget = Some(Forget::default());
            let seq = state.push(job)?;
            state.drop_older(seq, chat, place, true);
        }
        let unsent = state.seqs(|_, job| job.chat.as_deref() == Some(chat) && job.forget.is_none());
        state.remove_all(unsent);
        state.chats.remove(chat)?;
        self.changed.notify_all();
        Ok(())
    }

    /// The chat was deleted but its memory stays, so only our notes go.
    pub fn forget_record(&self, chat: &str) -> io::Result<()> {
        self.lock().chats.remove(chat)
    }

    /// Takes the turns from `from` on that closed by `at` out of memory: the
    /// chat's document is deleted and the turns before them are saved again. Ok
    /// once that is on disk. Safe to repeat.
    pub fn rewind_chat(&self, chat: &str, from: u64, at: u64) -> io::Result<()> {
        let mut state = self.lock();
        let Some(mut record) = state.chats.load(chat)? else {
            eprintln!("a chat was taken back, but nothing is known here of what it saved");
            return Ok(());
        };
        if from < record.since {
            eprintln!("a chat was taken back to before its turns were written down here: the oldest of those undone stay in memory");
        }
        let (undone, kept): (Vec<Turn>, Vec<Turn>) = std::mem::take(&mut record.turns)
            .into_iter()
            .partition(|t| t.turn >= from && t.at <= at);
        if undone.is_empty() {
            return Ok(());
        }
        let mut places: Vec<&Place> = Vec::new();
        for turn in &undone {
            if !places.contains(&&turn.place) {
                places.push(&turn.place);
            }
        }
        for place in places {
            let here = |t: &&Turn| t.place == *place;
            let stays: Vec<&Turn> = kept.iter().filter(here).collect();
            let all_known = record.since <= 1 && stays.iter().all(|t| t.whole);
            let mut forget = Forget::default();
            if !all_known {
                let gone = undone.iter().filter(here);
                forget.undone = gone.map(|t| t.content.clone()).collect();
            }
            for turn in stays.iter().filter(|t| t.whole) {
                let unsent = state.entries.values().flat_map(|e| &e.job.puts);
                forget.kept.push(Kept {
                    content: turn.content.clone(),
                    context: turn.context.clone(),
                    at: turn.at,
                    automatic: unsent
                        .filter(|put| put.automatic)
                        .any(|put| put.operation == turn.operation),
                });
            }
            let mut job = Job::new(place.clone(), Some(chat));
            job.forget = Some(forget);
            let seq = state.push(job)?;
            state.drop_older(seq, chat, place, false);
        }
        record.turns = kept;
        state.chats.save(&record)?;
        self.changed.notify_all();
        Ok(())
    }

    /// Takes no more jobs, and gives those being worked on `wait` to end. What
    /// is left is on disk.
    pub fn stop(&self, wait: Duration) {
        let mut state = self.lock();
        state.stopping = true;
        self.changed.notify_all();
        let _ = self
            .changed
            .wait_timeout_while(state, wait, |state| !state.busy.is_empty());
    }

    /// Works for as long as the program runs. Several threads may, so one
    /// chat's slow save does not hold up the others.
    pub fn work(&self) {
        loop {
            let (seq, mut job, server) = self.next();
            let done = step(&server, &mut job);
            self.lock().finish(seq, job, &server, done);
            self.changed.notify_all();
        }
    }

    fn next(&self) -> (u64, Job, Server) {
        let mut state = self.lock();
        loop {
            state.tidy();
            let wait = match state.pick() {
                Ok(found) => return found,
                Err(wait) => wait,
            };
            let woken = self.changed.wait_timeout(state, wait);
            state = woken.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// Becomes the program that sends, unless another one still is: during an
    /// update the old one can be finishing.
    fn claim(&mut self) {
        if self.ours || !self.open {
            return;
        }
        let Some(dir) = self.dir.clone() else {
            self.ours = true;
            return;
        };
        let lock = files::make_dir(&dir.join("queue")).and_then(|()| {
            File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(dir.join("queue.lock"))
        });
        match lock.map(|file| (file.try_lock(), file)) {
            Ok((Err(TryLockError::WouldBlock), _)) => return,
            Ok((Ok(()), file)) => self.lock = Some(file),
            // A folder without locks still has to be sent from.
            Ok((Err(TryLockError::Error(e)), _)) | Err(e) => {
                eprintln!("the save queue can't be locked: {e}");
            }
        }
        self.ours = true;
        self.load(&dir.join("queue"));
    }

    fn load(&mut self, dir: &Path) {
        for file in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = file.path();
            let name = file.file_name().to_string_lossy().into_owned();
            let seq = name.get(..20).and_then(|n| n.parse::<u64>().ok());
            // The number is the time it was queued, in microseconds.
            let old = |seq: u64| now_ms().saturating_sub(seq / 1_000) > MAX_FORGET_AGE;
            if name.ends_with(".tmp") || seq.is_some_and(old) {
                let _ = files::remove(&path);
                continue;
            }
            let Some(seq) = seq.filter(|_| name.ends_with(".json")) else {
                continue;
            };
            self.last = self.last.max(seq);
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) => {
                    eprintln!("a waiting save can't be read: {e}");
                    continue;
                }
            };
            let value: Option<Value> = serde_json::from_slice(&bytes).ok();
            // Left for the newer version that wrote it.
            if value
                .as_ref()
                .is_some_and(|v| v["v"].as_u64() > Some(VERSION.into()))
            {
                continue;
            }
            match value.map(serde_json::from_value::<Job>) {
                Some(Ok(job))
                    if job.forget.is_some() || job.watch.is_some() || !job.puts.is_empty() =>
                {
                    let entry = Entry {
                        job,
                        due: Instant::now(),
                        bytes: bytes.len(),
                        path: Some(path),
                    };
                    self.entries.insert(seq, entry);
                }
                _ => {
                    eprintln!("a waiting save is damaged and was put aside");
                    let _ = fs::rename(&path, path.with_extension("bad"));
                }
            }
        }
        // Another program, or one that was cut short, left these to us.
        for seq in self.seqs(|_, job| job.forget.is_some()) {
            if let Some(job) = self.entries.get(&seq).map(|e| e.job.clone()) {
                let chat = job.chat.as_deref().unwrap_or("");
                self.drop_older(seq, chat, &job.place, job.is_deletion());
            }
        }
        self.limit();
    }

    fn tidy(&mut self) {
        self.claim();
        let hour = Duration::from_secs(60 * 60);
        if !self.ours || self.tidied.is_some_and(|at| at.elapsed() < hour) {
            return;
        }
        self.tidied = Some(Instant::now());
        let now = now_ms();
        let old = self.seqs(|_, job| job.expired(now));
        if !old.is_empty() {
            eprintln!(
                "{} waiting saves or deletions were too old and were dropped",
                old.len()
            );
            self.remove_all(old);
        }
        self.chats.tidy();
    }

    fn end_pauses(&mut self) {
        self.everything = None;
        self.lanes.clear();
        for entry in self.entries.values_mut().filter(|e| e.job.watch.is_none()) {
            entry.due = Instant::now();
        }
    }

    fn seqs(&self, wanted: impl Fn(u64, &Job) -> bool) -> Vec<u64> {
        let found = self.entries.iter().filter(|(seq, e)| wanted(**seq, &e.job));
        found.map(|(seq, _)| *seq).collect()
    }

    fn push(&mut self, job: Job) -> io::Result<u64> {
        self.push_due(job, Duration::ZERO)
    }

    /// Written down before it is taken on.
    fn push_due(&mut self, job: Job, wait: Duration) -> io::Result<u64> {
        let seq = self.number();
        let bytes = serde_json::to_vec(&job)?;
        let path = match &self.dir {
            Some(dir) => {
                let dir = dir.join("queue");
                files::make_dir(&dir)?;
                let path = dir.join(format!("{seq:020}-{}.json", Uuid::new_v4()));
                files::write(&path, &bytes)?;
                Some(path)
            }
            None => None,
        };
        // The program that holds the lock, or the next one, finds the file.
        if self.ours {
            let entry = Entry {
                job,
                due: Instant::now() + wait,
                bytes: bytes.len(),
                path,
            };
            self.entries.insert(seq, entry);
            self.limit();
        }
        Ok(seq)
    }

    fn hold(&mut self, job: Job) {
        let seq = self.number();
        let entry = Entry {
            bytes: job.puts.iter().map(|p| p.item.to_string().len()).sum(),
            job,
            due: Instant::now(),
            path: None,
        };
        self.entries.insert(seq, entry);
        self.limit();
    }

    /// The time, so two programs' jobs sort together, and never twice.
    fn number(&mut self) -> u64 {
        self.last = (self.last + 1).max(now_ms() * 1_000);
        self.last
    }

    fn store(&mut self, seq: u64, job: Job, wait: Duration) {
        let Some(entry) = self.entries.get_mut(&seq) else {
            return;
        };
        match serde_json::to_vec(&job) {
            Ok(bytes) => {
                entry.bytes = bytes.len();
                let written = entry.path.as_ref().map(|path| files::write(path, &bytes));
                if let Some(Err(e)) = written {
                    eprintln!("the save queue can't be written: {e}");
                }
            }
            Err(e) => eprintln!("the save queue can't be written: {e}"),
        }
        entry.job = job;
        entry.due = Instant::now() + wait;
    }

    fn remove(&mut self, seq: u64) {
        let path = self.entries.remove(&seq).and_then(|entry| entry.path);
        if let Some(Err(e)) = path.map(|path| files::remove(&path)) {
            eprintln!("a finished save can't be removed from the queue: {e}");
        }
    }

    fn remove_all(&mut self, seqs: Vec<u64>) {
        for seq in seqs {
            self.remove(seq);
        }
    }

    /// Job `seq` deletes the chat's document at `place`, so what was queued for
    /// it before has no use. An earlier rewind has unless the chat itself goes:
    /// it can hold turns that are nowhere else.
    fn drop_older(&mut self, seq: u64, chat: &str, place: &Place, whole_chat: bool) {
        let older = self.seqs(|other, job| {
            other < seq
                && job.chat.as_deref() == Some(chat)
                && job.place == *place
                && (whole_chat || (job.forget.is_none() && job.puts.iter().all(|p| p.automatic)))
        });
        self.remove_all(older);
    }

    /// The oldest go first, and of those the ones the server already has.
    fn limit(&mut self) {
        let mut waiting = self.seqs(|_, job| job.forget.is_none());
        let size = |state: &State, seq: &u64| state.entries.get(seq).map_or(0, |e| e.bytes);
        let mut bytes: usize = waiting.iter().map(|seq| size(self, seq)).sum();
        if waiting.len() <= MAX_JOBS && bytes <= MAX_BYTES {
            return;
        }
        waiting.sort_by_key(|seq| (self.entries[seq].job.watch.is_none(), *seq));
        let mut left = waiting.len();
        let mut lost = 0;
        for seq in waiting {
            if left <= MAX_JOBS && bytes <= MAX_BYTES {
                break;
            }
            left -= 1;
            bytes -= size(self, &seq);
            lost += usize::from(self.entries[&seq].job.watch.is_none());
            self.remove(seq);
        }
        if lost > 0 {
            eprintln!("{lost} turns not saved: too many are waiting for the server");
        }
    }

    /// The server a job is for. A save for one that never took any goes to the
    /// current one (its address was wrong); any other waits for its own, so a
    /// conversation meant for one server never ends up on another.
    fn destination(&self, job: &Job, current: &str) -> String {
        let own = job.watch.is_some() || job.is_deletion();
        if own || self.accepted.contains(&job.place.server) {
            job.place.server.clone()
        } else {
            current.to_string()
        }
    }

    /// The oldest job that may be worked on now, or how long to wait for one.
    fn pick(&mut self) -> Result<(u64, Job, Server), Duration> {
        let now = Instant::now();
        let long = Duration::from_secs(60);
        if self.open && !self.ours {
            return Err(Duration::from_secs(1));
        }
        let Some(server) = self.server.clone().filter(|_| self.open && !self.stopping) else {
            return Err(long);
        };
        if let Some(pause) = self.everything.as_ref().filter(|p| p.until > now) {
            return Err(pause.until - now);
        }
        let current = server.id();
        let mut wait = long;
        let mut seen = HashSet::new();
        let mut found = None;
        for (seq, entry) in &self.entries {
            if self.destination(&entry.job, &current) != current {
                continue;
            }
            let lane = entry.job.lane(&current, *seq);
            if !seen.insert(lane.clone())
                || self.busy.contains_key(seq)
                || self.busy.values().any(|busy| *busy == lane)
                || (!self.saving && entry.job.is_held())
            {
                continue;
            }
            let paused = self.lanes.get(&lane).map_or(entry.due, |p| p.until);
            let due = entry.due.max(paused);
            if due > now {
                wait = wait.min(due - now);
                continue;
            }
            found = Some((*seq, entry.job.clone(), lane));
            break;
        }
        let Some((seq, mut job, lane)) = found else {
            return Err(wait);
        };
        if job.place.server != current {
            self.redirect(seq, &mut job, &current);
        }
        self.busy.insert(seq, lane);
        Ok((seq, job, server))
    }

    /// Written down before anything is sent, so a later deletion knows where.
    fn redirect(&mut self, seq: u64, job: &mut Job, current: &str) {
        let from = job.place.clone();
        job.place.server = current.to_string();
        // Nothing was ever saved there, so there is nothing to delete.
        if let Some(forget) = job.forget.take() {
            job.puts = pieces(job.chat.as_deref(), forget.kept);
        }
        self.store(seq, job.clone(), Duration::ZERO);
        let Some(chat) = &job.chat else { return };
        let moved = self.chats.load(chat).and_then(|record| match record {
            Some(mut record) => {
                record.relocate(&from, &job.place);
                self.chats.save(&record)
            }
            None => Ok(()),
        });
        if let Err(e) = moved {
            eprintln!("a chat's record can't be written: {e}");
        }
    }

    fn accept(&mut self, server: &str) {
        if !self.accepted.insert(server.to_string()) {
            return;
        }
        let Some(dir) = &self.dir else { return };
        let list = json!(self.accepted).to_string();
        if let Err(e) = files::write(&dir.join("servers.json"), list.as_bytes()) {
            eprintln!("the list of servers can't be written: {e}");
        }
    }

    fn finish(&mut self, seq: u64, mut job: Job, server: &Server, done: Result<Next, Failure>) {
        let lane = self.busy.remove(&seq).unwrap_or_default();
        // The settings can have changed while it was away.
        let current = self.server.as_ref() == Some(server);
        if current && done.is_ok() {
            self.everything = None;
            self.lanes.remove(&lane);
        }
        match done {
            Ok(Next::Taken) => {
                self.accept(&job.place.server);
                if job.puts.is_empty() || !self.entries.contains_key(&seq) {
                    return;
                }
                let taken = job.puts.remove(0);
                let watch = job.watching(taken.operation);
                if job.puts.is_empty() {
                    self.store(seq, watch, FIRST_LOOK);
                    return;
                }
                if let Err(e) = self.push_due(watch, FIRST_LOOK) {
                    eprintln!("a saved turn will not be checked: {e}");
                }
                job.failures = 0;
                self.store(seq, job, Duration::ZERO);
            }
            Ok(Next::Again(wait)) => self.store(seq, job, wait),
            Ok(Next::Finished) => self.remove(seq),
            Err(failure) if current => self.failed(seq, job, server, lane, failure),
            Err(_) => {}
        }
    }

    fn failed(&mut self, seq: u64, mut job: Job, server: &Server, lane: String, failure: Failure) {
        let (what, passes, why) = (job.what(), failure.may_pass(), failure.why);
        match failure.status {
            None => {
                let now = Instant::now();
                // Several can fail at once; that is one pause, not several.
                if self.everything.as_ref().is_none_or(|p| p.until <= now) {
                    let pause = Pause::after(self.everything.as_ref());
                    eprintln!("{what} yet, trying again in {} s: {why}", pause.seconds());
                    self.everything = Some(pause);
                }
            }
            Some(_) if job.watch.is_some() => {
                eprintln!("{what}: {why}");
                self.store(seq, job, REFUSED);
            }
            // A good status with an answer that is not Hindsight's counts too:
            // something else lives at that address.
            Some(200..=399 | 401..=405) => self.refused(seq, job, &why),
            Some(_) if !server.speaks_http() => self.refused(seq, job, &why),
            Some(status) if passes || job.forget.is_some() => {
                // The server being away is no fault of this turn.
                if status >= 500 && !(502..=504).contains(&status) && job.forget.is_none() {
                    job.failures += 1;
                    if job.failures >= MAX_FAILURES {
                        eprintln!("{what} after {MAX_FAILURES} tries: {why}");
                        self.lanes.remove(&lane);
                        self.give_up(seq, job);
                        return;
                    }
                }
                let pause = Pause::after(self.lanes.get(&lane));
                eprintln!("{what} yet, trying again in {} s: {why}", pause.seconds());
                self.lanes.insert(lane, pause);
                self.store(seq, job, Duration::ZERO);
            }
            Some(_) => {
                eprintln!("{what}: {why}");
                self.give_up(seq, job);
            }
        }
    }

    /// Nothing goes through until the user changes something. The job that
    /// found out goes last, in case it is refused for its bank alone.
    fn refused(&mut self, seq: u64, job: Job, why: &str) {
        eprintln!(
            "{}, trying again in an hour or when the settings change: {why}",
            job.what()
        );
        self.everything = Some(Pause {
            until: Instant::now() + REFUSED,
            step: 0,
        });
        self.store(seq, job, REFUSED + Duration::from_secs(60));
    }

    /// Drops the save that can't be sent, not those behind it.
    fn give_up(&mut self, seq: u64, mut job: Job) {
        if job.puts.len() <= 1 {
            self.remove(seq);
            return;
        }
        job.puts.remove(0);
        job.failures = 0;
        self.store(seq, job, Duration::ZERO);
    }
}

/// One call's worth of work on a job, without the queue's lock.
fn step(server: &Server, job: &mut Job) -> Result<Next, Failure> {
    if let Some(forget) = &mut job.forget {
        let document = document_of(job.chat.as_deref().unwrap_or(""));
        let next = delete_step(server, &job.place.bank, &document, forget)?;
        if let Next::Finished = next {
            let kept = job.forget.take().map(|f| f.kept).unwrap_or_default();
            job.puts = pieces(job.chat.as_deref(), kept);
            job.queued_at = now_ms();
            if !job.puts.is_empty() {
                return Ok(Next::Again(Duration::ZERO));
            }
        }
        return Ok(next);
    }
    if let Some(operation) = &job.watch {
        return match server.outcome(&job.place.bank, operation, CALL_WAIT) {
            Ok(Outcome::Done) => Ok(Next::Finished),
            Ok(Outcome::Working) => {
                // Looked at less and less often the longer it takes.
                let age = Duration::from_millis(now_ms().saturating_sub(job.queued_at));
                Ok(Next::Again(age.clamp(FIRST_LOOK, REFUSED)))
            }
            Ok(Outcome::Failed(why)) => redo(server, job, &why),
            // An older server does not say how a save went.
            Err(failure) if failure.status == Some(404) => Ok(Next::Finished),
            Err(failure) => Err(failure),
        };
    }
    let Some(put) = job.puts.first() else {
        return Ok(Next::Finished);
    };
    match server.retain(&job.place.bank, &put.item, &put.operation, CALL_WAIT) {
        // 409: this very save was taken before, under the bank's older name.
        Err(failure) if failure.status == Some(409) => {
            job.puts.remove(0);
            Ok(if job.puts.is_empty() {
                Next::Finished
            } else {
                Next::Again(Duration::ZERO)
            })
        }
        answer => answer.map(|()| Next::Taken),
    }
}

/// The server took a save and then could not work through it, for want of a
/// language model perhaps. It still has the words, so it is told to try again.
fn redo(server: &Server, job: &mut Job, why: &str) -> Result<Next, Failure> {
    let operation = job.watch.as_deref().unwrap_or("");
    match server.retry(&job.place.bank, operation, CALL_WAIT) {
        Err(failure) if matches!(failure.status, Some(404 | 409)) => {
            eprintln!("a turn was lost on the server: {why}");
            Ok(Next::Finished)
        }
        Err(failure) => Err(failure),
        Ok(()) => {
            let wait = REDO[(job.failures as usize).min(REDO.len() - 1)];
            eprintln!("the server could not save a turn and was told to try again; looking in {wait} s: {why}");
            job.failures += 1;
            Ok(Next::Again(Duration::from_secs(wait)))
        }
    }
}

/// Finished once the document is gone and nothing can bring it back.
fn delete_step(
    server: &Server,
    bank: &str,
    document: &str,
    forget: &mut Forget,
) -> Result<Next, Failure> {
    let refused = |failure: &Failure| failure.status == Some(403);
    let unfinished = match server.unfinished(bank, document, CALL_WAIT) {
        // A key for part of a bank may not list its operations.
        Err(failure) if refused(&failure) => Vec::new(),
        listed => listed?,
    };
    let stranded = forget.waits >= STRANDED;
    let mut waiting = false;
    for operation in &unfinished {
        // While the server's copy is still needed, what is on its way there is
        // needed too. A save being worked through may land after a cancel.
        let wait = if operation.processing {
            !stranded
        } else {
            !forget.undone.is_empty()
        };
        if wait {
            waiting = true;
            continue;
        }
        match server.cancel(bank, &operation.id, CALL_WAIT) {
            Err(failure) if refused(&failure) => waiting |= !stranded,
            answer => answer?,
        }
    }
    if waiting {
        forget.waits += 1;
        let seconds = 1 << forget.waits.min(9);
        return Ok(Next::Again(Duration::from_secs(seconds)));
    }
    if !forget.undone.is_empty() {
        let undone = std::mem::take(&mut forget.undone);
        match server.document(bank, document, CALL_WAIT)? {
            Some(Some(text)) => {
                let cut = cut(&text, &undone);
                let stays = &text[..cut.unwrap_or(text.len())];
                let last = forget.kept.last().map(|k| (k.context.clone(), k.at));
                forget.kept.retain(|k| !stays.contains(k.content.trim()));
                if cut.is_none() {
                    // What was taken back never got there.
                    return Ok(Next::Finished);
                }
                if !stays.trim().is_empty() {
                    let (context, at) = last.unwrap_or_else(|| {
                        ("conversation with a coding agent".to_string(), now_ms())
                    });
                    let whole = Kept {
                        content: format!("{}\n\n", stays.trim_end()),
                        context,
                        at,
                        automatic: false,
                    };
                    forget.kept.insert(0, whole);
                }
            }
            Some(None) => {
                eprintln!("the server keeps no text, so only a chat's newer turns are saved again");
            }
            None => {}
        }
        // On disk before the server's copy goes.
        return Ok(Next::Again(Duration::ZERO));
    }
    let was_there = server.delete_document(bank, document, CALL_WAIT)?;
    Ok(if was_there || !unfinished.is_empty() {
        Next::Again(LOOK_AGAIN)
    } else {
        Next::Finished
    })
}

/// Where the first of the undone turns begins in the document's text. The last
/// place each is found counts: people say the same thing twice.
fn cut(text: &str, undone: &[String]) -> Option<usize> {
    let mut end = None;
    for turn in undone.iter().rev() {
        let before = &text[..end.unwrap_or(text.len())];
        end = before.rfind(turn.trim()).or(end);
    }
    end
}

fn turn_job(closed: &Closed) -> Job {
    let turn = &closed.turn;
    let mut job = Job::new(turn.place.clone(), Some(&closed.chat));
    job.puts.push(Put {
        operation: turn.operation.clone(),
        item: item(&closed.chat, &turn.content, &turn.context, closed.timestamp),
        automatic: true,
    });
    job
}

/// The chat's document grows by one of these at a time.
fn item(chat: &str, content: &str, context: &str, at: Option<u64>) -> Value {
    let mut item = json!({
        "content": content,
        "context": context,
        "document_id": document_of(chat),
        "update_mode": "append",
    });
    // The server takes a save without one to be about now.
    if let Some(at) = at {
        item["timestamp"] = json!(iso(at));
    }
    item
}

fn document_of(chat: &str) -> String {
    format!("rma-chat-{chat}")
}

/// Turns to save again, those of one day together: the server works through
/// each save with a language model.
fn pieces(chat: Option<&str>, kept: Vec<Kept>) -> Vec<Put> {
    let mut joined: Vec<Kept> = Vec::new();
    for turn in kept {
        match joined.last_mut() {
            Some(last)
                if last.context == turn.context
                    && last.automatic == turn.automatic
                    && last.at / DAY == turn.at / DAY
                    && last.content.len() + turn.content.len() <= MAX_PIECE =>
            {
                last.content.push_str(&turn.content);
                last.at = turn.at;
            }
            _ => joined.push(turn),
        }
    }
    let put = |turn: Kept| Put {
        operation: Uuid::new_v4().to_string(),
        item: item(
            chat.unwrap_or(""),
            &turn.content,
            &turn.context,
            Some(turn.at),
        ),
        automatic: turn.automatic,
    };
    joined.into_iter().map(put).collect()
}

pub fn now_ms() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

/// Milliseconds since 1970 as ISO 8601.
fn iso(ms: u64) -> String {
    let (days, rest) = (ms / DAY, ms % DAY);
    // Howard Hinnant's civil_from_days, for dates after 1970.
    let z = days + 719_468;
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let (seconds, millis) = (rest / 1_000, rest % 1_000);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hsq-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn server(url: &str) -> Server {
        Server {
            url: url.into(),
            key: Some("sk-secret".into()),
            known_as: None,
        }
    }

    fn place(server: &Server) -> Place {
        Place {
            server: server.id(),
            bank: "bank".into(),
        }
    }

    fn closed(server: &Server, chat: &str, n: u64) -> Closed {
        Closed {
            chat: chat.into(),
            turn: Turn {
                turn: n,
                at: n * 1_000,
                operation: Uuid::new_v4().to_string(),
                place: place(server),
                content: format!("User: message {n}\n\n"),
                context: "talk".into(),
                whole: true,
            },
            timestamp: Some(n * 1_000),
        }
    }

    fn opened(dir: &Path, server: &Server) -> Queue {
        let queue = Queue::default();
        queue.aim(Some(server.clone()), true);
        queue.open(Some(dir.to_path_buf()));
        queue
    }

    fn away() -> Failure {
        Failure {
            status: None,
            why: "away".into(),
        }
    }

    fn answered(status: u16) -> Failure {
        Failure {
            status: Some(status),
            why: format!("answered {status}"),
        }
    }

    /// The content of the job that is next, and its number.
    fn picked(state: &mut State) -> Option<(u64, Job, Server)> {
        state.pick().ok()
    }

    fn content(job: &Job) -> &str {
        job.puts[0].item["content"].as_str().unwrap()
    }

    #[test]
    fn times_are_written_as_iso_8601() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(iso(1_766_500_000_123), "2025-12-23T14:26:40.123Z");
    }

    #[test]
    fn the_undone_turns_are_cut_at_the_first_of_them() {
        let undone = ["User: go on\n\n".to_string(), "User: more\n\n".into()];
        let text = "User: go on\n\n\nUser: b\n\n\nUser: go on\n\n\nUser: more\n\n";
        assert_eq!(cut(text, &undone), text.rfind("User: go on"));
        assert_eq!(cut("User: b", &undone), None);
        // One that never arrived does not hide the other.
        assert_eq!(cut("x User: more", &undone), Some(2));
    }

    #[test]
    fn turns_of_one_day_are_saved_again_together() {
        let kept = |content: &str, at: u64, automatic: bool| Kept {
            content: content.into(),
            context: "talk".into(),
            at,
            automatic,
        };
        let puts = pieces(
            Some("c"),
            vec![
                kept("a", 1, false),
                kept("b", 2, false),
                kept("c", DAY, false),
                kept("d", DAY + 1, true),
            ],
        );
        let said: Vec<&str> = puts
            .iter()
            .map(|p| p.item["content"].as_str().unwrap())
            .collect();
        assert_eq!(said, ["ab", "c", "d"]);
        assert_eq!(puts[0].item["timestamp"], "1970-01-01T00:00:00.002Z");
        assert_eq!(puts[0].item["document_id"], "rma-chat-c");
    }

    #[test]
    fn jobs_survive_in_order_without_the_key_or_the_address() {
        let dir = scratch("order");
        let home = server("http://memory.example:9");
        let queue = opened(&dir, &home);
        let first = closed(&home, "c", 1);
        queue.save_turn(&first).unwrap();
        queue.save_turn(&first).unwrap();
        queue.save_turn(&closed(&home, "c", 2)).unwrap();
        drop(queue);

        let files = dir.join("queue");
        for file in fs::read_dir(&files).unwrap().flatten() {
            let text = fs::read_to_string(file.path()).unwrap();
            assert!(!text.contains("sk-secret") && !text.contains("memory.example"));
        }
        fs::write(files.join("00000000000000000009-x.json.1.tmp"), "{").unwrap();
        let damaged = format!("{:020}-x", now_ms() * 1_000);
        fs::write(files.join(format!("{damaged}.json")), "{").unwrap();
        let newer = format!("{:020}-y.json", now_ms() * 1_000);
        fs::write(files.join(&newer), r#"{"v": 2}"#).unwrap();

        let queue = opened(&dir, &home);
        let mut state = queue.lock();
        assert_eq!(state.entries.len(), 2);
        assert!(files.join(format!("{damaged}.bad")).is_file());
        assert!(files.join(&newer).is_file());
        let (seq, job, to) = picked(&mut state).unwrap();
        assert!(content(&job).contains("message 1"));
        assert!(job.has(&first.turn.operation));
        assert!(picked(&mut state).is_none(), "one at a time in a chat");
        state.finish(seq, job, &to, Ok(Next::Taken));
        let (_, job, _) = picked(&mut state).unwrap();
        assert!(content(&job).contains("message 2"));
        drop(state);
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_one_program_sends() {
        let dir = scratch("two");
        let home = server("http://a");
        let first = opened(&dir, &home);
        let second = opened(&dir, &home);
        second.save_turn(&closed(&home, "c", 1)).unwrap();
        assert!(picked(&mut second.lock()).is_none());
        drop(first);
        second.lock().claim();
        assert!(picked(&mut second.lock()).is_some());
        drop(second);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_changes_servers_only_if_its_own_never_took_one() {
        let dir = scratch("servers");
        let (wrong, home, cloud) = (server("http://a"), server("http://b"), server("http://c"));
        let queue = opened(&dir, &wrong);
        queue.save_turn(&closed(&wrong, "c", 1)).unwrap();
        queue.aim(Some(home.clone()), true);
        let mut state = queue.lock();
        let (seq, job, to) = picked(&mut state).unwrap();
        assert_eq!(job.place, place(&home));
        let record = state.chats.load("c").unwrap().unwrap();
        assert_eq!(record.places, [place(&home)]);
        assert_eq!(record.turns[0].place, place(&home));
        state.finish(seq, job, &to, Ok(Next::Taken));
        drop(state);

        queue.save_turn(&closed(&home, "c", 2)).unwrap();
        queue.aim(Some(cloud), true);
        assert!(picked(&mut queue.lock()).is_none());
        queue.aim(Some(home), true);
        assert!(picked(&mut queue.lock()).is_some());
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_kind_of_failure_holds_up_what_it_should() {
        let dir = scratch("failures");
        let home = server("http://a");
        let queue = opened(&dir, &home);
        queue.save_turn(&closed(&home, "one", 1)).unwrap();
        queue.save_turn(&closed(&home, "two", 1)).unwrap();
        let mut state = queue.lock();

        let (seq, job, to) = picked(&mut state).unwrap();
        state.finish(seq, job, &to, Err(answered(500)));
        let (other, job, to) = picked(&mut state).unwrap();
        assert_ne!(other, seq, "another chat goes on");
        state.finish(other, job, &to, Err(away()));
        assert!(picked(&mut state).is_none());
        assert_eq!(state.entries[&seq].job.failures, 1);
        assert_eq!(state.entries[&other].job.failures, 0);

        state.end_pauses();
        let (seq, job, to) = picked(&mut state).unwrap();
        state.finish(seq, job, &to, Err(answered(401)));
        assert!(picked(&mut state).is_none());
        assert_eq!(state.entries.len(), 2);

        state.end_pauses();
        let (seq, job, to) = picked(&mut state).unwrap();
        state.finish(seq, job, &to, Err(answered(422)));
        assert_eq!(state.entries.len(), 1);

        let (seq, mut job, to) = picked(&mut state).unwrap();
        job.failures = MAX_FAILURES - 1;
        state.finish(seq, job, &to, Err(answered(500)));
        assert!(state.entries.is_empty());
        drop(state);
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn turning_saving_off_holds_turns_but_not_notes_or_deletions() {
        let queue = Queue::default();
        let home = server("http://a");
        queue.open(None);
        queue.aim(Some(home.clone()), false);
        queue.save_turn(&closed(&home, "c", 1)).unwrap();
        assert!(picked(&mut queue.lock()).is_none());
        queue
            .send_later(place(&home), json!({"content": "note"}), "op".into())
            .unwrap();
        assert!(picked(&mut queue.lock()).unwrap().1.has("op"));
        queue.delete_chat("d", Some(place(&home))).unwrap();
        assert!(picked(&mut queue.lock()).unwrap().1.forget.is_some());
    }

    #[test]
    fn a_deleted_chat_leaves_nothing_but_the_deletions() {
        let dir = scratch("deleted");
        let home = server("http://a");
        let queue = opened(&dir, &home);
        queue.save_turn(&closed(&home, "c", 1)).unwrap();
        queue.save_turn(&closed(&home, "other", 1)).unwrap();
        let mut moved = closed(&home, "c", 2);
        moved.turn.place.bank = "second".into();
        queue.save_turn(&moved).unwrap();
        for _ in 0..2 {
            queue.delete_chat("c", Some(place(&home))).unwrap();
        }
        let state = queue.lock();
        let jobs: Vec<&Job> = state.entries.values().map(|e| &e.job).collect();
        let deletions = jobs.iter().filter(|j| j.is_deletion()).count();
        assert_eq!((jobs.len(), deletions), (3, 2));
        assert!(state.chats.load("c").unwrap().is_none());
        assert_eq!(fs::read_dir(dir.join("queue")).unwrap().count(), 3);
        drop(state);
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rewound_chat_is_deleted_and_its_kept_turns_wait_behind_that() {
        let dir = scratch("rewound");
        let home = server("http://a");
        let queue = opened(&dir, &home);
        for n in 1..=3 {
            queue.save_turn(&closed(&home, "c", n)).unwrap();
        }
        // Turn 3 of a later run closed after the chat was taken back.
        queue.rewind_chat("c", 2, 2_500).unwrap();
        let mut state = queue.lock();
        assert_eq!(state.entries.len(), 1);
        let turns = state.chats.load("c").unwrap().unwrap().turns;
        let left: Vec<u64> = turns.iter().map(|t| t.turn).collect();
        assert_eq!(left, [1, 3]);
        let (_, job, _) = picked(&mut state).unwrap();
        let forget = job.forget.unwrap();
        assert!(forget.undone.is_empty(), "every turn is known");
        assert_eq!(forget.kept.len(), 2);
        assert!(forget.kept[0].content.contains("message 1"));
        drop(state);

        // Nothing of it is left to undo, so a repeat changes nothing.
        queue.rewind_chat("c", 2, 2_500).unwrap();
        assert_eq!(queue.lock().entries.len(), 1);
        drop(queue);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_oldest_turns_go_when_too_many_wait() {
        let queue = Queue::default();
        queue.open(None);
        let home = server("http://a");
        queue.delete_chat("gone", Some(place(&home))).unwrap();
        let mut state = queue.lock();
        for n in 1..=MAX_JOBS as u64 + 5 {
            state.hold(turn_job(&closed(&home, "c", n)));
        }
        assert_eq!(state.entries.len(), MAX_JOBS + 1);
        let mut left = state.entries.values();
        assert!(left.next().unwrap().job.is_deletion());
        assert!(content(&left.next().unwrap().job).contains("message 6\n"));
    }
}
