//! The opaque id of a session started in this worktree, from its daemon.
use crate::{Home, Request, exchange};
use std::io;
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
