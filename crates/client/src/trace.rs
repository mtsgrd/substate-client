//! Numeric, run-local diagnostics. The checkpoint and the worktree never
//! enter the event buffer.
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use substate_client::{Recorder, advice_events, behavior::Link};
use substate_protocol::{
    SessionId, Signal,
    diagnostics::{Diagnostic, Event, Mode},
};

pub struct Trace {
    mode: Mode,
    start: Duration,
    sessions: BTreeMap<SessionId, u64>,
    next: u64,
    handles: u64,
    pub log: Recorder,
    journal: Option<PathBuf>,
}

impl Trace {
    pub fn new(mode: Mode, start: Duration) -> Self {
        Self {
            mode,
            start,
            sessions: BTreeMap::new(),
            next: 1,
            handles: Diagnostic::HANDLES,
            log: Recorder::default(),
            journal: None,
        }
    }

    pub fn persist(&mut self, home: &Path) {
        self.journal = Some(home.join("timeline.jsonl"));
    }

    /// The first row says that this daemon assigns handles.
    pub fn begin(&mut self, now: Duration) {
        let link = Link {
            position: 0,
            correlation: Diagnostic::HANDLES,
        };
        self.linked(Event::DaemonStart, now, None, link);
    }

    /// A fresh handle for one signal or lease request in this run.
    pub fn link(&mut self, position: u64) -> Link {
        self.handles += 1;
        Link {
            position,
            correlation: self.handles,
        }
    }

    pub fn event(&mut self, event: Event, now: Duration, id: Option<&SessionId>, position: u64) {
        let link = Link {
            position,
            correlation: position,
        };
        self.linked(event, now, id, link);
    }

    pub fn linked(&mut self, event: Event, now: Duration, id: Option<&SessionId>, link: Link) {
        let session = id.map_or(0, |id| {
            let handle = *self.sessions.entry(id.clone()).or_insert_with(|| {
                self.next += 1;
                self.next - 1
            });
            if event == Event::End {
                self.sessions.remove(id);
            }
            handle
        });
        let row = Diagnostic {
            mode: self.mode,
            elapsed_ms: (now - self.start).as_millis() as u64,
            session,
            correlation: link.correlation,
            position: link.position,
            event,
        };
        self.log.record(row);
        if let Some(path) = &self.journal {
            // Diagnostics must never delay recovery on an unwritable disk.
            let _ = append(path, self.start, &row);
        }
    }

    pub fn printed(&mut self, now: Duration, id: &SessionId, signal: &Signal) -> Link {
        let link = self.link(signal.position);
        for &event in advice_events(signal.advice) {
            self.linked(event, now, Some(id), link);
        }
        self.linked(Event::Printed, now, Some(id), link);
        link
    }
}

// Retain the previous segment across restarts without reading user data back
// into the daemon. Only the daemon lock owner writes. No paths enter a row.
const SEGMENT: u64 = 256 * 1024;
fn append(path: &Path, started: Duration, row: &Diagnostic) -> io::Result<()> {
    #[derive(serde::Serialize)]
    struct Entry<'a> {
        started_ms: u64,
        #[serde(flatten)]
        diagnostic: &'a Diagnostic,
    }
    let mut line = serde_json::to_vec(&Entry {
        started_ms: started.as_millis() as u64,
        diagnostic: row,
    })?;
    line.push(b'\n');
    if let Ok(meta) = path.symlink_metadata() {
        if !meta.is_file() {
            return Err(io::Error::other("expected regular timeline"));
        }
        if meta.len() + line.len() as u64 > SEGMENT {
            fs::rename(path, path.with_extension("previous.jsonl"))?;
        }
    }
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?
        .write_all(&line)
}

/// A timeline that held this many bytes, after a change ten seconds in.
#[cfg(test)]
fn timeline(held: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let held = vec![0; usize::try_from(held).unwrap()];
    fs::write(dir.path().join("timeline.jsonl"), held).unwrap();
    let mut trace = Trace::new(Mode::SubstateOnly, Duration::from_secs(10));
    trace.persist(dir.path());
    let session = SessionId("private".into());
    trace.event(Event::Changed, Duration::from_secs(11), Some(&session), 42);
    dir
}

#[test]
fn a_full_timeline_is_put_aside() {
    let dir = timeline(SEGMENT);
    let previous = dir.path().join("timeline.previous.jsonl");
    assert_eq!(fs::metadata(previous).unwrap().len(), SEGMENT);
}

#[test]
fn a_timeline_persists_times_and_no_names() {
    let dir = timeline(0);
    let text = fs::read_to_string(dir.path().join("timeline.jsonl")).unwrap();
    let row: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(row["started_ms"], 10000);
    assert_eq!(row["elapsed_ms"], 1000);
    assert!(!text.contains("private"));
}
