//! A role is a key in the store: `substate role` defines it and
//! `substate watch --role` waits for its work. Instructions stay with the agent.
use crate::{Home, registration};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use substate_client::remote::{EventStream, Remote};
use substate_protocol::{
    SessionId,
    roles::{Action, Reply, Selector},
    routing::Operation,
};

pub(super) fn run(args: &[&str]) -> io::Result<()> {
    match args {
        ["release", name, "--session", session] => {
            ask(name, Action::Release, session)?;
            writeln!(io::stdout(), "released {name}")
        }
        [name, "--remove", "--session", session] => {
            ask(name, Action::Define { when: None }, session).map(drop)
        }
        [name, flags @ .., "--session", session] => {
            let when = selector(flags)?;
            ask(name, Action::Define { when: Some(when) }, session).map(drop)
        }
        _ => Err(io::Error::other(crate::HELP)),
    }
}

fn selector(flags: &[&str]) -> io::Result<Selector> {
    let mut when = Selector {
        key: String::new(),
        equals: None,
    };
    for pair in flags.chunks(2) {
        match pair {
            ["--key", key] => when.key = (*key).into(),
            ["--is", value] => when.equals = Some((*value).into()),
            _ => return Err(io::Error::other(crate::HELP)),
        }
    }
    if when.key.is_empty() {
        return Err(io::Error::other("expected --key KEY"));
    }
    Ok(when)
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
