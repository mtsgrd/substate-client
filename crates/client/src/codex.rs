//! A Desktop notification is a reminder to read, never the delivery itself.
//! Keep the pending flag across turns. Ordinary reads must not unlock it.
mod turn;
use crate::{Action, Request, exchange, fixture_mode, runtime::Home};
use crate::{Reply, read_reply, send};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Write};
use std::process::{Command, Stdio};
use std::{env, fs, io};
use substate_protocol::{SessionId, delivery::WakeQueue, diagnostics::Event};

#[derive(Serialize, Deserialize)]
pub(crate) struct Status {
    pub registration: SessionId,
    pub cursor: u64,
    pub printing: bool,
}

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

pub(super) fn status(home: &Home, session: &str) -> io::Result<Option<Status>> {
    let Some(stream) = home.client(false)? else {
        return Ok(None);
    };
    let mut body = Vec::new();
    exchange(
        stream,
        Request::WatchStatus(SessionId(session.into())),
        &mut body,
    )?;
    Ok(serde_json::from_slice(&body)?)
}

fn guarded(session: &str, registration: SessionId, action: Action) -> io::Result<Request> {
    Ok(Request::Session {
        id: SessionId(session.into()),
        dir: env::current_dir()?,
        fixture: fixture_mode()?,
        guard: Some(registration),
        action,
    })
}

enum QueueFailure {
    Unloaded,
    Unknown,
}

fn enqueue(thread: &str, session: &str) -> Result<(), QueueFailure> {
    let message = format!(
        "Substate update for {session}. Use the registered worktree and Substate home. Run substate codex receive --session {session}, act on current advice, and rearm substate codex watch --session {session} in the background even when idle or the read is empty. Never restart an explicitly retired session."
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

pub fn run(home: &Home, action: &str, session: &str) -> io::Result<()> {
    let thread =
        env::var("CODEX_THREAD_ID").map_err(|_| io::Error::other("run inside Codex Desktop"))?;
    if !valid(&thread) || !valid(session) {
        return Err(io::Error::other(
            "expected simple thread and session identifiers",
        ));
    }
    let key = format!("codex-{thread}");
    // Serialize publication and consumption, including a receive that races
    // the return of "codex queue". Never hold this lock while awaiting work.
    let state = home.lock_file(&format!("{key}.state.lock"))?;
    state.lock()?;
    let file = home.path().join(&key);
    let mut pending = match fs::read(&file) {
        Ok(bytes) => {
            let (owner, q): (String, Pending) = serde_json::from_slice(&bytes)?;
            if owner != session {
                return Err(io::Error::other(
                    "receive or dismiss the other session's wake first",
                ));
            }
            q
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Pending::default(),
        Err(e) => return Err(e),
    };
    match action {
        "watch" => {
            let Some(initial) = status(home, session)? else {
                return Ok(());
            };
            if pending.queue.pending()
                && pending.registration.as_ref() == Some(&initial.registration)
            {
                // One reminder already covers whatever is unread now.
                let _ = crate::reminder(session, 0, Event::Coalesced);
                return Ok(());
            }
            if pending.queue.pending() {
                fs::remove_file(&file)?;
                pending = Pending::default();
            }
            // Only a watcher can create a pending reminder. While we are
            // the sole watcher, a stale receive or dismiss can safely see none.
            let watcher = home.lock_file(&format!("{key}.lock"))?;
            match watcher.try_lock() {
                Ok(()) => (),
                Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
                Err(e) => return Err(e.into()),
            }
            state.unlock()?;
            let Some(pos) = wait_and_queue(
                home,
                session,
                &thread,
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
        "receive" | "dismiss" => {
            if pending.queue.receive().is_some() {
                let event = if action == "receive" {
                    if let Some(registration) = pending.registration
                        && let Some(stream) = home.client(false)?
                    {
                        exchange(
                            stream,
                            guarded(session, registration, Action::Read)?,
                            io::stdout().lock(),
                        )?;
                    }
                    Event::Consumed
                } else {
                    Event::Dismissed
                };
                fs::remove_file(file)?;
                let _ = crate::reminder(session, 0, event);
            }
            Ok(())
        }
        _ => Err(io::Error::other("expected watch, receive or dismiss")),
    }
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
    send(
        &stream,
        &guarded(session, registration.clone(), Action::Codex)?,
    )?;
    let mut reader = BufReader::new(&stream);
    let mut pending: Option<turn::Pending> = None;
    let mut rejected_turn = None;
    loop {
        if !reader.buffer().is_empty()
            || match &pending {
                None => true,
                Some(wake) => !wake.changed(&stream)?,
            }
        {
            match read_reply(&mut reader)? {
                Reply::Done => return Ok(None),
                Reply::Error(message) => return Err(io::Error::other(message)),
                Reply::CheckActivity => {
                    send(&stream, &Request::Active)?;
                    continue;
                }
                Reply::Advice(None) => {
                    pending = None;
                    continue;
                }
                Reply::Advice(Some(pos)) => {
                    // Subscribe before checking to cover completion during setup.
                    pending = Some(turn::Pending::subscribe(thread, &stream, pos)?);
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
                    "Could not confirm the Codex reminder. Run substate read --session {session} and rearm substate codex watch --session {session} in the open thread."
                )));
            }
            rejected_turn = Some(turn);
            let _ = writeln!(
                io::stderr(),
                "Codex thread unloaded. Waiting for the next completed turn. To check now, run substate read --session {session}."
            );
        }
    }
}
