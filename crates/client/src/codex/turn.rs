//! Query only the newest turn's lifecycle, never its items. A separate local
//! app-server sees even an active Desktop thread as unloaded. In its persisted
//! turn list an unfinished turn can look interrupted with no completion time.
use rustix::event::{PollFd, PollFlags, poll};
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};

// Keep one metadata client for the lifetime of an outstanding wake. An
// idle watch with no advice has neither a child nor a filesystem watch.
pub(super) struct Pending {
    pub position: u64,
    changes: Changes,
    server: Child,
}

impl Pending {
    /// None once the daemon speaks before Codex answers.
    pub(super) fn subscribe(
        thread: &str,
        stream: &UnixStream,
        position: u64,
    ) -> io::Result<Option<Self>> {
        let changes = Changes::subscribe(thread, stream)?;
        let server = Command::new("codex")
            .args(["app-server", "--listen", "stdio://"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut pending = Self {
            position,
            changes,
            server,
        };
        let input = pending.server.stdin.as_mut().expect("piped stdin");
        let output = pending.server.stdout.as_mut().expect("piped stdout");
        let info = json!({"name":"substate","version":env!("CARGO_PKG_VERSION")});
        writeln!(
            input,
            "{}",
            json!({"id":1,"method":"initialize","params":{"clientInfo":info}})
        )?;
        if reply(output, stream, 1)?.is_none() {
            return Ok(None);
        }
        writeln!(input, "{}", json!({"method":"initialized","params":{}}))?;
        Ok(Some(pending))
    }

    pub(super) fn changed(&self, stream: &UnixStream) -> io::Result<bool> {
        self.changes.changed(stream)
    }

    pub(super) fn completed_turn(
        &mut self,
        thread: &str,
        stream: &UnixStream,
        rejected: Option<&Value>,
    ) -> io::Result<Option<Value>> {
        let input = self.server.stdin.as_mut().expect("piped stdin");
        let output = self.server.stdout.as_mut().expect("piped stdout");
        let params =
            json!({"threadId":thread,"itemsView":"notLoaded","limit":1,"sortDirection":"desc"});
        writeln!(
            input,
            "{}",
            json!({"id":2,"method":"thread/turns/list","params":params})
        )?;
        let answer = reply(output, stream, 2)?;
        Ok(answer.and_then(|turns| completion(&turns["data"][0], rejected)))
    }
}

// Writes can repeat for a single completion. Prefer the turn ID since
// distinct turns may finish in the same second. Keep no turn contents.
fn completion(turn: &Value, rejected: Option<&Value>) -> Option<Value> {
    if turn["itemsView"] != "notLoaded"
        || !turn["completedAt"].is_number()
        || !matches!(
            turn["status"].as_str(),
            Some("completed" | "interrupted" | "failed")
        )
    {
        return None;
    }
    let key = if turn["id"].as_str().is_some_and(|id| !id.is_empty()) {
        &turn["id"]
    } else {
        &turn["completedAt"]
    };
    (Some(key) != rejected).then(|| key.clone())
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

// Codex can take long to start on a busy computer, and nobody waits on this:
// giving up would leave the thread without a reminder. So wait for as long as
// Codex runs, or until the daemon speaks, which makes the answer obsolete.
fn reply(
    output: &mut std::process::ChildStdout,
    stream: &UnixStream,
    id: u64,
) -> io::Result<Option<Value>> {
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    while buf.len() < 65536 {
        let mut fds = [
            PollFd::new(stream, PollFlags::IN),
            PollFd::new(&*output, PollFlags::IN),
        ];
        poll(&mut fds, None)?;
        if !fds[0].revents().is_empty() {
            return Ok(None);
        }
        let n = output.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some(end) = buf.iter().position(|&b| b == b'\n') {
            let mut message: Value = serde_json::from_slice(&buf[..end])?;
            if message["id"] == id {
                return message
                    .get_mut("result")
                    .map(|result| Some(result.take()))
                    .ok_or_else(|| io::Error::other("Codex did not return turn metadata"));
            }
            buf.drain(..=end);
        }
    }
    Err(io::Error::other("Codex turn status unavailable"))
}

// Desktop owns its app server. A second CLI cannot subscribe to that server's
// turn/completed events. Use writes as invalidations only. Never read or parse
// the transcript. Only thread/turns/list can establish completion.
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

pub(super) fn rollout(thread: &str) -> io::Result<PathBuf> {
    let root = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".codex")))
        .ok_or_else(|| io::Error::other("missing Codex home"))?;
    find(&root.join("sessions"), 3, &format!("-{thread}.jsonl"))?.ok_or_else(|| {
        io::Error::other("no local Codex turn events available; use substate watch --now")
    })
}

fn find(dir: &Path, depth: usize, suffix: &str) -> io::Result<Option<PathBuf>> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if depth == 0 {
            if name.starts_with("rollout-")
                && name.ends_with(suffix)
                && entry.file_type()?.is_file()
            {
                return Ok(Some(entry.path()));
            }
        } else if name.bytes().all(|b| b.is_ascii_digit())
            && entry.file_type()?.is_dir()
            && let Some(file) = find(&entry.path(), depth - 1, suffix)?
        {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

// Directory-level FSEvents can defer notification until Desktop closes its
// writer. Watch the file itself for writes, alongside the daemon socket.
#[cfg(target_os = "macos")]
struct Changes(kqueue::Watcher);

#[cfg(target_os = "macos")]
impl Changes {
    pub(super) fn subscribe(thread: &str, stream: &UnixStream) -> io::Result<Self> {
        use kqueue::{EventFilter, FilterFlag, Watcher};
        use std::os::fd::AsRawFd;
        let mut events = Watcher::new()?;
        events.add_fd(
            stream.as_raw_fd(),
            EventFilter::EVFILT_READ,
            FilterFlag::empty(),
        )?;
        events.add_filename(
            rollout(thread)?,
            EventFilter::EVFILT_VNODE,
            FilterFlag::NOTE_WRITE | FilterFlag::NOTE_DELETE | FilterFlag::NOTE_RENAME,
        )?;
        events.watch()?;
        Ok(Self(events))
    }

    pub(super) fn changed(&self, _stream: &UnixStream) -> io::Result<bool> {
        use kqueue::{EventData, Vnode};
        match self.0.poll_forever(None).map(|event| event.data) {
            Some(EventData::Vnode(Vnode::Write)) => Ok(true),
            Some(EventData::ReadReady(_)) => Ok(false),
            Some(EventData::Error(e)) => Err(e),
            _ => Err(io::Error::other("lost Codex turn event source")),
        }
    }
}

#[cfg(target_os = "linux")]
struct Changes(std::os::fd::OwnedFd);

#[cfg(target_os = "linux")]
impl Changes {
    pub(super) fn subscribe(thread: &str, _stream: &UnixStream) -> io::Result<Self> {
        use rustix::fs::inotify::{self, WatchFlags};
        let events = inotify::init(inotify::CreateFlags::CLOEXEC)?;
        inotify::add_watch(
            &events,
            rollout(thread)?,
            WatchFlags::MODIFY | WatchFlags::DELETE_SELF | WatchFlags::MOVE_SELF,
        )?;
        Ok(Self(events))
    }

    pub(super) fn changed(&self, stream: &UnixStream) -> io::Result<bool> {
        use rustix::fs::inotify::{ReadFlags, Reader};
        let mut fds = [
            PollFd::new(stream, PollFlags::IN),
            PollFd::new(&self.0, PollFlags::IN),
        ];
        poll(&mut fds, None)?;
        if !fds[0].revents().is_empty() {
            return Ok(false);
        }
        let mut buf = [std::mem::MaybeUninit::uninit(); 4096];
        let mut reader = Reader::new(&self.0, &mut buf);
        let event = reader.next()?;
        if event
            .events()
            .intersects(ReadFlags::MODIFY | ReadFlags::QUEUE_OVERFLOW)
        {
            Ok(true)
        } else {
            Err(io::Error::other("lost Codex turn event source"))
        }
    }
}

#[cfg(test)]
fn ended(id: &Value, at: &Value) -> Value {
    json!({"id":id, "itemsView":"notLoaded", "status":"completed", "completedAt":at})
}

#[test]
fn only_a_new_completion_can_retry_a_rejected_reminder() {
    let turn = ended(&json!("a"), &json!(123));
    let rejected = completion(&turn, None).unwrap();
    for (id, at, retried) in [
        (json!("a"), json!(123), None),
        (json!("a"), json!(124), None),
        (json!("b"), Value::Null, None),
        (json!("b"), json!(123), Some(json!("b"))),
    ] {
        assert_eq!(completion(&ended(&id, &at), Some(&rejected)), retried);
    }
}

#[test]
fn a_turn_without_an_id_is_known_by_its_completion() {
    let turn = ended(&Value::Null, &json!(123));
    let rejected = completion(&turn, None).unwrap();
    assert_eq!(completion(&turn, Some(&rejected)), None);
}
