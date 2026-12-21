//! The opaque id of a session started in this worktree, from its daemon.
use crate::{Home, Request, exchange};
use std::io;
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
            checkout: crate::git_setup::discover(&std::env::current_dir()?)
                .map_err(io::Error::other)?,
        },
        &mut id,
    )?;
    let id = String::from_utf8(id).map_err(io::Error::other)?;
    if id.is_empty() {
        return Err(io::Error::other("missing registration"));
    }
    Ok(SessionId(id))
}
