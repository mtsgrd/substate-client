//! Only a listener for a known registration may follow a daemon restart.
//! Never resend a write, a lease request, or advice already sent to stdout.
//! A listener whose daemon went without `daemon stop` starts it again,
//! once: if that one goes too, the listener ends with the error.
use crate::runtime::Revival;
use crate::{Home, Reply, Request, exchange, read_reply, send};
use serde::{Deserialize, Serialize};
use std::io::{self, BufReader, ErrorKind};
use std::os::unix::net::UnixStream;
use substate_protocol::SessionId;

#[derive(Serialize, Deserialize)]
pub(crate) struct Status {
    pub registration: SessionId,
    pub cursor: u64,
    pub printing: bool,
}

pub(super) fn status(home: &Home, session: &str) -> io::Result<Option<Status>> {
    let Some(stream) = home.client(false)? else {
        return Ok(None);
    };
    status_from(stream, session)
}

fn status_from(stream: UnixStream, session: &str) -> io::Result<Option<Status>> {
    let mut body = Vec::new();
    exchange(
        stream,
        Request::WatchStatus(SessionId(session.into())),
        &mut body,
    )?;
    Ok(serde_json::from_slice(&body)?)
}

pub(super) struct Replies<'a> {
    reader: BufReader<UnixStream>,
    resume: Option<(&'a Home, Request)>,
    // Whether this listener has started a daemon.
    started: bool,
    pub blocking: bool,
}

/// How a listener ends after `daemon stop`.
#[derive(Debug)]
pub(super) struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the daemon was stopped")
    }
}

impl std::error::Error for Stopped {}

pub(super) fn stopped(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<Stopped>())
}

impl<'a> Replies<'a> {
    pub fn open(
        stream: UnixStream,
        mut request: Request,
        home: Option<&'a Home>,
    ) -> io::Result<Self> {
        let blocking = matches!(&request, Request::Session { action, .. } if action.waits());
        let mut resume = None;
        if let Some(home) = home
            && !home.is_embedded()
            && let Request::Session {
                action, id, guard, ..
            } = &mut request
            && action.waits()
        {
            // Desktop pins before checking its pending file. Never replace
            // that guard with a newer registration for the same name.
            if guard.is_none() {
                *guard = status(home, &id.0)?.map(|s| s.registration);
            }
            if guard.is_some() {
                resume = Some(home);
            }
        }
        let result = send(&stream, &request);
        // The daemon has it now. It may be old by the time this listens again.
        if let Request::Session { said, .. } = &mut request {
            (said.title, said.doing) = (None, None);
        }
        let mut replies = Self {
            reader: BufReader::new(stream),
            resume: resume.map(|home| (home, request)),
            started: false,
            blocking,
        };
        if let Err(error) = result {
            replies.reconnect(error)?;
        }
        Ok(replies)
    }

    pub fn stream(&self) -> &UnixStream {
        self.reader.get_ref()
    }

    pub fn buffered(&self) -> bool {
        !self.reader.buffer().is_empty()
    }

    // None means the daemon changed. No output or tool errors reach the retry path.
    pub fn next(&mut self) -> io::Result<Option<Reply>> {
        let error = match read_reply(&mut self.reader) {
            Ok(reply) => return Ok(Some(reply)),
            Err(error) => error,
        };
        self.reconnect(error)?;
        Ok(None)
    }

    pub fn printed(&mut self) -> io::Result<()> {
        self.resume = None;
        send(self.stream(), &Request::Printed)
    }

    fn reconnect(&mut self, error: io::Error) -> io::Result<()> {
        let Some((home, request @ Request::Session { id, guard, .. })) = &self.resume else {
            return Err(error);
        };
        if !matches!(
            error.kind(),
            ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
        ) {
            return Err(error);
        }
        let stream = match home.revive(!self.started)? {
            Revival::Running(stream) => stream,
            Revival::Started(stream) => {
                self.started = true;
                stream
            }
            Revival::Stopped => return Err(io::Error::other(Stopped)),
            Revival::Down => return Err(error),
        };
        if let Some(status) = status_from(stream, &id.0)?
            && guard.as_ref() == Some(&status.registration)
            && let Some(stream) = home.client(false)?
        {
            send(&stream, request)?;
            self.reader = BufReader::new(stream);
            return Ok(());
        }
        Err(error)
    }
}
