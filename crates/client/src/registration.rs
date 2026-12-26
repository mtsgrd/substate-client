//! The opaque id of a session started in this worktree, from its daemon.
use crate::{Action, Home, Request, exchange, fixture_mode};
use std::{env, io};
use substate_client::remote::Remote;
use substate_protocol::SessionId;

pub(super) fn registration(home: &Home, name: &str) -> io::Result<SessionId> {
    let stream = home.connect()?.ok_or_else(|| {
        io::Error::other("expected a running daemon and an existing registration in this worktree")
    })?;
    let mut id = vec![];
    exchange(
        stream,
        Request::Registration {
            id: SessionId(name.to_owned()),
            checkout: crate::git_setup::checkout()?,
        },
        &mut id,
    )?;
    let id = String::from_utf8(id).map_err(io::Error::other)?;
    if id.is_empty() {
        return Err(io::Error::other("missing registration"));
    }
    Ok(SessionId(id))
}

/// A request for the session only while it is the one registered so.
pub(super) fn guarded(
    session: &str,
    registration: SessionId,
    action: Action,
) -> io::Result<Request> {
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

/// Tell the daemon what the session is doing, for a watch that asks it for
/// nothing else. The guard keeps a retired session retired.
pub(super) fn say(
    home: &Home,
    session: &str,
    registration: &SessionId,
    doing: Option<&str>,
) -> io::Result<()> {
    if let Some(doing) = doing
        && let Some(stream) = home.client(false)?
    {
        let mut request = guarded(session, registration.clone(), Action::Start)?;
        if let Request::Session { said, .. } = &mut request {
            said.doing = Some(doing.to_owned());
        }
        exchange(stream, request, io::sink())?;
    }
    Ok(())
}

/// The one session started in this worktree. None where there is none or
/// several, or no daemon to ask: what asks can do without.
pub(super) fn only_session_here() -> Option<SessionId> {
    let checkout = crate::git_setup::checkout().ok()?;
    let stream = Home::private().ok()?.connect().ok()??;
    let mut id = vec![];
    exchange(stream, Request::OnlySession { checkout }, &mut id).ok()?;
    let id = String::from_utf8(id).ok()?;
    (!id.is_empty()).then_some(SessionId(id))
}

/// The service and the session to ask it as, for a command that needs a
/// workspace: `what` names it to a session that has none.
pub(super) fn connect(session: &str, what: &str) -> io::Result<(Remote, SessionId)> {
    let home = Home::private()?;
    if home.is_embedded() {
        return Err(io::Error::other(format!(
            "{what} require a configured personal workspace"
        )));
    }
    let id = registration(&home, session)?;
    Ok((Remote::open(home.path()).map_err(io::Error::other)?, id))
}
