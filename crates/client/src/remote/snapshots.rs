//! One exact query per authenticated response. The viewer controls reconnect
//! and cancellation independently of the daemon's advice stream.
use super::{Access, EventStream, Remote, checks, keys, pairing, wire};
use serde::Deserialize;
use std::io::{self, BufRead, Read};

pub enum Update {
    Status(Option<Box<keys::Record>>),
    Checks(checks::Snapshot),
    Statuses(Vec<Option<keys::Record>>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Failure { error: u16 },
    Snapshot(wire::Frame<wire::Response>),
}

const INVALID: &str = "invalid status stream";
const DOWN: &str = "service unavailable";
const ENDED: &str = "machine access ended";

fn decode(query: &wire::Selector, line: &[u8]) -> Result<Update, &'static str> {
    use wire::{Frame::V1, Response, Selector};
    match (query, serde_json::from_slice(line).map_err(|_| INVALID)?) {
        (_, Line::Failure { error: 503 }) => Err(DOWN),
        (_, Line::Failure { error: 401 }) => Err(ENDED),
        (_, Line::Failure { error: 403 }) => Err("machine access denied"),
        (_, Line::Failure { error: 413 }) => Err("request exceeds service limits"),
        (Selector::Status(key), Line::Snapshot(V1(Response::Keys { records }))) => {
            Remote::validate_status(key, true, records)
                .map(|record| Update::Status(record.map(Box::new)))
        }
        (Selector::Statuses(names), Line::Snapshot(V1(Response::Keys { records }))) => {
            let mut rows = vec![None; names.len()];
            for record in records {
                let index = names
                    .iter()
                    .position(|name| *name == record.key)
                    .ok_or(INVALID)?;
                if record.version == 0 || rows[index].replace(record).is_some() {
                    return Err(INVALID);
                }
            }
            Ok(Update::Statuses(rows))
        }
        (Selector::Checks(commit), Line::Snapshot(V1(Response::Checks { snapshot }))) => {
            Remote::validate_checks(commit, snapshot).map(Update::Checks)
        }
        _ => Err(INVALID),
    }
}

impl Remote {
    pub fn watch(
        &self,
        viewer: wire::Viewer,
        mut emit: impl FnMut(Result<Update, &'static str>) -> bool + Send + 'static,
    ) -> io::Result<EventStream> {
        self.spawn_stream(move |remote| {
            if let Err(message) = remote.read_stream(&viewer, |row| emit(Ok(row))) {
                emit(Err(message));
            }
        })
    }

    fn read_stream(
        &self,
        viewer: &wire::Viewer,
        mut emit: impl FnMut(Update) -> bool,
    ) -> Result<(), &'static str> {
        let endpoint = if self.repository.is_some() {
            pairing::SNAPSHOTS
        } else {
            wire::SNAPSHOTS
        };
        let mut input = self
            .stream(endpoint, viewer, wire::NDJSON)?
            .ok_or("stream_unsupported")?;
        let mut frame = Vec::new();
        loop {
            frame.clear();
            const MAX: u64 = 1024 * 1024;
            let count = input
                .by_ref()
                .take(MAX)
                .read_until(b'\n', &mut frame)
                .map_err(|_| DOWN)?;
            if count == 0 || !frame.ends_with(b"\n") {
                return Err(if count as u64 == MAX { INVALID } else { DOWN });
            }
            if frame.trim_ascii().is_empty() {
                continue;
            }
            let update = decode(&viewer.selector, &frame).map_err(|message| {
                // A snapshot stream ends with the token that opened it. The
                // next one shows whether the run itself has ended.
                if message == ENDED && matches!(self.access, Access::Cloud(_)) {
                    DOWN
                } else {
                    message
                }
            })?;
            if !emit(update) {
                return Ok(());
            }
        }
    }
}
