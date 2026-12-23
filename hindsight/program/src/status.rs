//! What the plugin's settings page says about it (`status`), told only when it
//! changes and at most four times a second.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const APART: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    NeedsSetup,
    Working,
    Ready,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    state: State,
    title: String,
    detail: String,
    progress: Option<f64>,
    /// Ids from openremote.json's `actions` that belong to this moment.
    actions: &'static [&'static str],
}

impl Status {
    pub fn new(state: State, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Status {
            state,
            title: title.into(),
            detail: detail.into(),
            progress: None,
            actions: &[],
        }
    }

    pub fn progress(mut self, part: f64) -> Self {
        self.progress = Some((part.clamp(0.0, 1.0) * 100.0).round() / 100.0);
        self
    }

    pub fn actions(mut self, ids: &'static [&'static str]) -> Self {
        self.actions = ids;
        self
    }

    fn params(&self) -> Value {
        let state = match self.state {
            State::NeedsSetup => "needs_setup",
            State::Working => "working",
            State::Ready => "ready",
            State::Error => "error",
        };
        let mut params = json!({"state": state, "title": self.title, "detail": self.detail,
            "actions": self.actions});
        if let Some(progress) = self.progress {
            params["progress"] = json!(progress);
        }
        params
    }
}

#[derive(Default)]
pub struct Board {
    last: Mutex<Option<(Status, Instant)>>,
}

impl Board {
    pub fn show(&self, status: Status) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((before, at)) = &*last {
            // Only a step of the same work can be skipped: more of them follow.
            let step = Status {
                progress: status.progress,
                ..before.clone()
            } == status;
            if *before == status || (step && at.elapsed() < APART) {
                return;
            }
            std::thread::sleep(APART.saturating_sub(at.elapsed()));
        }
        crate::send(json!({"jsonrpc": "2.0", "method": "status", "params": status.params()}));
        *last = Some((status, Instant::now()));
    }
}
