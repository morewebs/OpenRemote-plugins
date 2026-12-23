//! What the plugin keeps about each chat, one private file per chat: where its
//! turns were saved, so they can be deleted there, and what they said, so the
//! turns that stay can be saved again when the chat is taken back.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files;

/// The least recently used chats go first, then the words of older ones.
const MAX_CHATS: usize = 5_000;
const MAX_TEXT: u64 = 256 * 1024 * 1024;
/// One chat's words; past it the oldest turns keep only their beginning.
const MAX_CHAT_TEXT: usize = 2 * 1024 * 1024;
/// Enough of a turn to find it again in the server's copy.
const HEAD_CHARS: usize = 300;

/// A server (its id, never its address) and a memory bank on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub server: String,
    pub bank: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    pub turn: u64,
    /// When it closed, in milliseconds since 1970.
    pub at: u64,
    pub operation: String,
    #[serde(flatten)]
    pub place: Place,
    pub content: String,
    pub context: String,
    /// False once only the beginning of `content` is left.
    pub whole: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Record {
    pub chat: String,
    /// The turn this record began at. Earlier ones were saved unrecorded, if
    /// at all.
    pub since: u64,
    /// The bank each bank setting stood for while the chat's folder was there:
    /// a worktree can be removed during the very turn that is then saved.
    pub banks: BTreeMap<String, String>,
    pub places: Vec<Place>,
    pub turns: Vec<Turn>,
}

impl Record {
    pub fn new(chat: &str, since: u64) -> Self {
        Record {
            chat: chat.into(),
            since,
            ..Record::default()
        }
    }

    pub fn add(&mut self, turn: Turn) {
        if !self.places.contains(&turn.place) {
            self.places.push(turn.place.clone());
        }
        self.turns.push(turn);
        self.shorten(MAX_CHAT_TEXT);
    }

    /// Everything kept for `from` on a server that never took any of it is
    /// now meant for `to`.
    pub fn relocate(&mut self, from: &Place, to: &Place) {
        let turns = self.turns.iter_mut().map(|t| &mut t.place);
        for place in turns.chain(&mut self.places).filter(|p| *p == from) {
            *place = to.clone();
        }
    }

    fn shorten(&mut self, max: usize) {
        let mut size: usize = self.turns.iter().map(|t| t.content.len()).sum();
        for turn in self.turns.iter_mut().filter(|t| t.whole) {
            if size <= max {
                break;
            }
            size -= turn.content.len();
            if let Some((end, _)) = turn.content.char_indices().nth(HEAD_CHARS) {
                turn.content.truncate(end);
                turn.whole = false;
            }
            size += turn.content.len();
        }
    }
}

/// Without a folder only the banks and places are kept, in memory.
#[derive(Default)]
pub struct Chats {
    dir: Option<PathBuf>,
    memory: HashMap<String, Record>,
}

impl Chats {
    pub fn open(dir: PathBuf) -> Self {
        Chats {
            dir: Some(dir),
            memory: HashMap::new(),
        }
    }

    pub fn load(&self, chat: &str) -> io::Result<Option<Record>> {
        let Some(dir) = &self.dir else {
            return Ok(self.memory.get(chat).cloned());
        };
        let path = file_of(dir, chat);
        let bytes = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        match serde_json::from_slice(&bytes) {
            Ok(record) => Ok(Some(record)),
            Err(e) => {
                eprintln!("a chat's record can't be read and starts anew: {e}");
                files::remove(&path)?;
                Ok(None)
            }
        }
    }

    pub fn save(&mut self, record: &Record) -> io::Result<()> {
        let Some(dir) = &self.dir else {
            let mut record = record.clone();
            record.turns.clear();
            if self.memory.len() >= MAX_CHATS && !self.memory.contains_key(&record.chat) {
                self.memory.clear();
            }
            self.memory.insert(record.chat.clone(), record);
            return Ok(());
        };
        files::make_dir(dir)?;
        files::write(&file_of(dir, &record.chat), &serde_json::to_vec(record)?)
    }

    pub fn remove(&mut self, chat: &str) -> io::Result<()> {
        self.memory.remove(chat);
        match &self.dir {
            Some(dir) => files::remove(&file_of(dir, chat)),
            None => Ok(()),
        }
    }

    /// Drops what was saved on one server, whose memory is gone.
    pub fn forget_server(&mut self, server: &str) -> io::Result<()> {
        self.memory.clear();
        let Some(Ok(listed)) = self.dir.as_ref().map(fs::read_dir) else {
            return Ok(());
        };
        for file in listed.flatten() {
            let record = fs::read(file.path()).ok();
            let record = record.and_then(|r| serde_json::from_slice::<Record>(&r).ok());
            let Some(mut record) = record else { continue };
            if record.places.iter().any(|p| p.server == server) {
                record.places.retain(|p| p.server != server);
                record.turns.retain(|t| t.place.server != server);
                self.save(&record)?;
            }
        }
        Ok(())
    }

    /// Keeps the folder within its limits.
    pub fn tidy(&self) {
        self.tidy_to(MAX_CHATS, MAX_TEXT);
    }

    fn tidy_to(&self, max_chats: usize, max_text: u64) {
        let Some(Ok(listed)) = self.dir.as_ref().map(fs::read_dir) else {
            return;
        };
        let mut kept: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        for file in listed.flatten() {
            let path = file.path();
            let Ok(about) = file.metadata() else { continue };
            if path.extension().is_some_and(|e| e == "json") {
                let used = about.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                kept.push((used, about.len(), path));
            } else {
                let _ = files::remove(&path);
            }
        }
        kept.sort();
        let mut size: u64 = kept.iter().map(|(_, size, _)| size).sum();
        let extra = kept.len().saturating_sub(max_chats);
        for (_, bytes, path) in kept.drain(..extra) {
            size -= bytes;
            let _ = files::remove(&path);
        }
        for (_, bytes, path) in kept {
            if size <= max_text {
                break;
            }
            let record = fs::read(&path).ok();
            let record = record.and_then(|r| serde_json::from_slice::<Record>(&r).ok());
            let Some(mut record) = record else { continue };
            record.shorten(0);
            let Ok(short) = serde_json::to_vec(&record) else {
                continue;
            };
            if (short.len() as u64) < bytes && files::write(&path, &short).is_ok() {
                size -= bytes - short.len() as u64;
            }
        }
    }
}

/// A chat id is any text (a terminal chat's is no UUID), a file name is not.
fn file_of(dir: &Path, chat: &str) -> PathBuf {
    let name = Uuid::parse_str(chat)
        .unwrap_or_else(|_| Uuid::new_v5(&Uuid::NAMESPACE_OID, chat.as_bytes()));
    dir.join(format!("{name}.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(n: u64, content: &str) -> Turn {
        Turn {
            turn: n,
            at: n,
            operation: format!("op-{n}"),
            place: Place {
                server: "s".into(),
                bank: "b".into(),
            },
            content: content.into(),
            context: "c".into(),
            whole: true,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hsc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_record_survives_and_its_name_never_leaves_the_folder() {
        let dir = scratch("record");
        let mut chats = Chats::open(dir.clone());
        let mut record = Record::new("../../native-x", 2);
        record.add(turn(2, "hello"));
        chats.save(&record).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        let mut chats = Chats::open(dir.clone());
        let read = chats.load("../../native-x").unwrap().unwrap();
        assert_eq!((read.since, read.turns.len(), read.places.len()), (2, 1, 1));
        chats.remove("../../native-x").unwrap();
        assert!(chats.load("../../native-x").unwrap().is_none());
        chats.remove("../../native-x").unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_oldest_words_are_shortened_first() {
        let mut record = Record::new("c", 1);
        record.add(turn(1, &"é".repeat(MAX_CHAT_TEXT / 4)));
        record.add(turn(2, &"b".repeat(MAX_CHAT_TEXT / 4)));
        assert!(record.turns.iter().all(|t| t.whole));
        record.add(turn(3, &"c".repeat(MAX_CHAT_TEXT / 2)));
        let whole: Vec<bool> = record.turns.iter().map(|t| t.whole).collect();
        assert_eq!(whole, [false, true, true]);
        assert_eq!(record.turns[0].content.chars().count(), HEAD_CHARS);
    }

    #[test]
    fn the_folder_stays_within_its_limits() {
        let dir = scratch("limits");
        let mut chats = Chats::open(dir.clone());
        for name in ["a", "b", "c"] {
            let mut record = Record::new(name, 1);
            record.add(turn(1, &name.repeat(5_000)));
            chats.save(&record).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        fs::write(dir.join("x.json.1.tmp"), "half").unwrap();
        chats.tidy_to(2, 7_000);
        assert!(chats.load("a").unwrap().is_none());
        assert!(!chats.load("b").unwrap().unwrap().turns[0].whole);
        assert!(chats.load("c").unwrap().unwrap().turns[0].whole);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
