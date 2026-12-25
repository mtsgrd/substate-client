//! Inside Codex Desktop, `substate watch` queues a reminder in the thread
//! after a turn, and `substate watch --now` delivers what it announced.
//! A Desktop notification is a reminder to read, never the delivery itself.
//! Keep the pending flag across turns. Plain reads of advice must not unlock it.
mod turn;
use crate::{Action, Request, exchange, fixture_mode, identity, runtime::Home};
use crate::{
    Reply,
    listener::{Replies, status},
};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::{env, fs, io};
use substate_protocol::{SessionId, delivery::WakeQueue, diagnostics::Event};

#[derive(Default, Serialize, Deserialize)]
struct Pending {
    #[serde(flatten)]
    queue: WakeQueue,
    // Older pending files have no registration. They cannot safely identify
    // the recipient after a name has been reused.
    #[serde(default)]
    registration: Option<SessionId>,
}

fn valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

fn guarded(session: &str, registration: SessionId, action: Action) -> io::Result<Request> {
    Ok(Request::Session {
        id: SessionId(session.into()),
        dir: env::current_dir()?,
        fixture: fixture_mode()?,
        guard: Some(registration),
        action,
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
    })
}

enum QueueFailure {
    Unloaded,
    Unknown,
}

fn enqueue(thread: &str, session: &str) -> Result<(), QueueFailure> {
    let message = format!(
        "Substate update for {session}. Use the registered worktree and Substate home. Run substate watch --now --session {session}, act on current advice, and rearm substate watch --session {session} in the background even when idle or the read is empty. Never restart an explicitly retired session."
    );
    let output = Command::new("codex")
        .args(["queue", "--thread", thread, "--message", &message])
        .stdout(Stdio::null())
        .output()
        .map_err(|_| QueueFailure::Unknown)?;
    // Retry only an explicit refusal. A lost response could hide a successful
    // enqueue. Never relay Desktop's raw error or log its contents.
    if output.status.success() {
        Ok(())
    } else if output.status.code().is_some()
        && String::from_utf8_lossy(&output.stderr).contains(
            "thread/queue/add failed: direct app-server input is not allowed for unloaded spawned sub-agents",
        )
    {
        Err(QueueFailure::Unloaded)
    } else {
        Err(QueueFailure::Unknown)
    }
}

// The Desktop bridge needs a Codex CLI on PATH and this thread's local turn
// events. Without either, a plain watch still exits on advice.
fn usable(thread: &str) -> bool {
    env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|dir| dir.join("codex").is_file()))
        && turn::rollout(thread).is_ok()
}

/// Handle `watch` and `watch --now` inside Codex Desktop. False leaves the
/// command to the ordinary listener.
pub fn intercept(args: &[&str], doing: Option<&str>) -> io::Result<bool> {
    let (now, session) = match args {
        ["watch"] => (false, None),
        ["watch", "--now"] => (true, None),
        ["watch", "--session", name] => (false, Some(*name)),
        ["watch", "--now", "--session", name] => (true, Some(*name)),
        _ => return Ok(false),
    };
    let Ok(thread) = env::var("CODEX_THREAD_ID") else {
        return Ok(false);
    };
    let session = match session {
        Some(name) => name.to_owned(),
        None => identity::default_session()?.0,
    };
    let home = Home::private()?;
    if now {
        return if valid(&thread) {
            receive(&home, &thread, &session)
        } else {
            Ok(false)
        };
    }
    if !valid(&thread) || !valid(&session) || !usable(&thread) {
        writeln!(
            io::stderr(),
            "Codex reminders are unavailable here. This watch exits on advice: rearm it after each wake."
        )?;
        return Ok(false);
    }
    watch(&home, &thread, &session, doing)?;
    Ok(true)
}

// Serialize publication and consumption, including a read that races the
// return of "codex queue". Never hold this lock while awaiting work.
fn load(home: &Home, thread: &str, session: &str) -> io::Result<(fs::File, PathBuf, Pending)> {
    let key = format!("codex-{thread}");
    let state = home.lock_file(&format!("{key}.state.lock"))?;
    state.lock()?;
    let file = home.path().join(&key);
    let pending = match fs::read(&file) {
        Ok(bytes) => {
            let (owner, q): (String, Pending) = serde_json::from_slice(&bytes)?;
            if owner != session {
                return Err(io::Error::other(format!(
                    "read the other session's wake first: substate watch --now --session {owner}"
                )));
            }
            q
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Pending::default(),
        Err(e) => return Err(e),
    };
    Ok((state, file, pending))
}

// Deliver what a queued reminder announced and clear it. With none queued,
// the ordinary read prints any waiting advice instead.
fn receive(home: &Home, thread: &str, session: &str) -> io::Result<bool> {
    if !valid(session) {
        return Ok(false);
    }
    let (_state, file, mut pending) = load(home, thread, session)?;
    if pending.queue.receive().is_none() {
        return Ok(false);
    }
    if let Some(registration) = pending.registration
        && let Some(stream) = home.client(false)?
    {
        exchange(
            stream,
            guarded(session, registration, Action::Read)?,
            io::stdout().lock(),
        )?;
    }
    fs::remove_file(file)?;
    let _ = crate::reminder(session, 0, Event::Consumed);
    Ok(true)
}

fn watch(home: &Home, thread: &str, session: &str, says: Option<&str>) -> io::Result<()> {
    let (state, file, mut pending) = load(home, thread, session)?;
    let Some(initial) = status(home, session)? else {
        return Ok(());
    };
    if let Some(says) = says
        && let Some(stream) = home.client(false)?
    {
        // Whether or not another watcher runs. The guard keeps a retired
        // session retired.
        let mut request = guarded(session, initial.registration.clone(), Action::Start)?;
        if let Request::Session { said, .. } = &mut request {
            said.doing = Some(says.to_owned());
        }
        crate::exchange(stream, request, io::sink())?;
    }
    if pending.queue.pending() && pending.registration.as_ref() == Some(&initial.registration) {
        // One reminder already covers whatever is unread now.
        let _ = crate::reminder(session, 0, Event::Coalesced);
        return Ok(());
    }
    if pending.queue.pending() {
        fs::remove_file(&file)?;
        pending = Pending::default();
    }
    // Only a watcher can create a pending reminder. While we are
    // the sole watcher, a stale read can safely see none.
    let watcher = home.lock_file(&format!("codex-{thread}.lock"))?;
    match watcher.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    state.unlock()?;
    let Some(pos) = wait_and_queue(
        home,
        session,
        thread,
        &initial.registration,
        &state,
        &mut pending.queue,
    )?
    else {
        return Ok(());
    };
    pending.registration = Some(initial.registration);
    let temp = file.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec(&(session, pending))?)?;
    fs::rename(temp, file)?;
    let _ = crate::reminder(session, pos, Event::Queued);
    Ok(())
}

// Keep the single watcher armed across direct reads and explicit rejections.
// On success return holding the publication lock until the reminder is saved.
fn wait_and_queue(
    home: &Home,
    session: &str,
    thread: &str,
    registration: &SessionId,
    state: &fs::File,
    queue: &mut WakeQueue,
) -> io::Result<Option<u64>> {
    let Some(stream) = home.client(false)? else {
        return Ok(None);
    };
    let request = guarded(session, registration.clone(), Action::Codex)?;
    let mut replies = Replies::open(stream, request, Some(home))?;
    let mut pending: Option<turn::Pending> = None;
    let mut rejected_turn = None;
    loop {
        if replies.buffered()
            || match &pending {
                None => true,
                Some(wake) => !wake.changed(replies.stream())?,
            }
        {
            let Some(reply) = replies.next()? else {
                // The old turn watcher held the old socket. The replacement
                // daemon will announce any advice that is still unread.
                pending = None;
                continue;
            };
            match reply {
                Reply::Done => return Ok(None),
                Reply::Error(message) => return Err(io::Error::other(message)),
                Reply::Advice(None) => {
                    pending = None;
                    continue;
                }
                Reply::Advice(Some(pos)) => {
                    // Subscribe before checking to cover completion during setup.
                    pending = Some(turn::Pending::subscribe(thread, replies.stream(), pos)?);
                }
                _ => return Err(io::Error::other("unexpected watch response")),
            }
        }
        let wake = pending.as_mut().expect("pending turn");
        let pos = wake.position;
        if let Some(turn) = wake.completed_turn(thread, rejected_turn.as_ref())? {
            state.lock()?;
            let Some(current) = status(home, session)? else {
                return Ok(None);
            };
            if current.registration != *registration {
                return Ok(None);
            }
            if current.printing || current.cursor >= pos {
                state.unlock()?;
                continue;
            }
            let failure = match queue.offer(pos, || enqueue(thread, session)) {
                Ok(sent) => return Ok(sent.map(|_| pos)),
                Err(failure) => failure,
            };
            state.unlock()?;
            let _ = crate::reminder(session, pos, Event::QueueFailed);
            if matches!(failure, QueueFailure::Unknown) {
                return Err(io::Error::other(format!(
                    "Could not confirm the Codex reminder. Run substate watch --now --session {session} and rearm substate watch --session {session} in the open thread."
                )));
            }
            rejected_turn = Some(turn);
            let _ = writeln!(
                io::stderr(),
                "Codex thread unloaded. Waiting for the next completed turn. To check now, run substate watch --now --session {session}."
            );
        }
    }
}
