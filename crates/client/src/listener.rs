//! Only a listener for a known registration may follow a daemon restart.
//! Never resend a write, a lease request, or advice already sent to stdout.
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
    pub blocking: bool,
}

impl<'a> Replies<'a> {
    pub fn open(
        stream: UnixStream,
        mut request: Request,
        home: Option<&'a Home>,
    ) -> io::Result<Self> {
        let blocking = matches!(&request, Request::Session { action, .. } if action.blocks());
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
        let mut replies = Self {
            reader: BufReader::new(stream),
            resume: resume.map(|home| (home, request)),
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
            Ok(Reply::CheckActivity) if self.blocking => {
                match send(self.stream(), &Request::Active) {
                    Ok(()) => return Ok(Some(Reply::CheckActivity)),
                    Err(error) => error,
                }
            }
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
        if let Some((home, request @ Request::Session { id, guard, .. })) = &self.resume
            && matches!(
                error.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
            )
            && let Some(status) = status(home, &id.0)?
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
