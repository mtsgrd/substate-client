//! A role is a key in the store: `substate set substate/roles/NAME` defines
//! it and `substate watch --role` waits for its work. Instructions stay with
//! the agent.
use crate::{Home, registration};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use substate_client::remote::{EventStream, Remote};
use substate_protocol::{
    SessionId,
    roles::{Action, Reply},
    routing::Operation,
};

/// Hand back the work this session holds for the role.
pub(super) fn release(name: &str, session: &str) -> io::Result<()> {
    ask(name, Action::Release, session)?;
    writeln!(io::stdout(), "released {name}")
}

fn connect(session: &str) -> io::Result<(Remote, SessionId)> {
    let home = Home::private()?;
    if home.is_embedded() {
        return Err(io::Error::other(
            "roles require a configured personal workspace",
        ));
    }
    let id = registration::registration(&home, session)?;
    Ok((Remote::open(home.path()).map_err(io::Error::other)?, id))
}

fn request(remote: &Remote, id: &SessionId, name: &str, action: Action) -> io::Result<Reply> {
    remote
        .routing(
            id,
            Operation::Role {
                name: name.into(),
                action,
            },
        )
        .map_err(io::Error::other)?
        .role
        .ok_or_else(|| io::Error::other("missing role reply"))
}

fn ask(name: &str, action: Action, session: &str) -> io::Result<Reply> {
    action.validate(name).map_err(io::Error::other)?;
    let (remote, id) = connect(session)?;
    request(&remote, &id, name, action)
}

/// Print this session's work for the role and exit, waiting until it has
/// some. The server wakes it when the role's key changes. Nothing asks on a clock.
pub(super) fn watch(name: &str, session: &str) -> io::Result<()> {
    Action::Watch.validate(name).map_err(io::Error::other)?;
    let (remote, id) = connect(session)?;
    // Listen before asking, so work that appears in between still wakes it.
    let (mut reader, writer) = UnixStream::pair()?;
    let _stream = remote.subscribe(vec![id.clone()], writer)?;
    loop {
        if let Some(work) = request(&remote, &id, name, Action::Watch)?.assignment {
            let e = work.evidence;
            return writeln!(
                io::stdout(),
                "{}",
                serde_json::json!({"role":name,"key":e.key,"value":e.value,"commit":e.commit})
            );
        }
        let mut byte = [0];
        match reader.read(&mut byte)? {
            0 => return Err(io::Error::other(LOST)),
            _ if byte[0] == EventStream::RESCAN => return Err(io::Error::other(STALE)),
            _ => {}
        }
    }
}

const LOST: &str = "lost the connection to Substate; run substate watch --role again";
const STALE: &str = "this session has ended; run substate start, then substate watch --role again";
