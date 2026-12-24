//! Workspace admission uses one connection per job. Waiting has no retry
//! loop. After a grant, only a confirmed finish can relinquish the slot.
use super::{EventStream, Remote, events::next_event};
use std::io::{self, BufRead};
use std::sync::mpsc;
use substate_protocol::{
    SessionId,
    groups::{self, Group, Request},
};

impl Remote {
    fn group_endpoint(&self) -> &'static str {
        if self.repository.is_some() {
            groups::PAIRED
        } else {
            groups::OPERATOR
        }
    }

    pub fn groups(&self, request: &Request) -> Result<Vec<Group>, &'static str> {
        request.validate()?;
        if matches!(request, Request::Run { .. }) {
            return Err("a queued run requires an event stream");
        }
        self.post(self.group_endpoint(), request)
    }

    /// Wait for a slot in queue `name`. `waiting` runs once, if the service
    /// queues the job before granting it.
    pub fn admit(
        &self,
        name: &str,
        limit: u32,
        job: &str,
        session: Option<SessionId>,
        waiting: impl FnOnce() + Send + 'static,
    ) -> io::Result<EventStream> {
        let request = Request::Run {
            name: name.into(),
            limit,
            job: job.into(),
            session,
        };
        request.validate().map_err(io::Error::other)?;
        let (sender, receiver) = mpsc::sync_channel(0);
        let stream = self.spawn_stream(move |remote| {
            let input = remote
                .event_source(remote.group_endpoint(), &request)
                .map_err(io::Error::other)
                .and_then(|input| await_grant(input, waiting));
            match input {
                Ok(mut input) => {
                    if sender.send(Ok(())).is_ok() {
                        // Drain keepalives while the child runs. A network loss
                        // after admission cannot prove that the job stopped.
                        let _ = io::copy(&mut input, &mut io::sink());
                    }
                }
                Err(error) => {
                    let _ = sender.send(Err(error));
                }
            }
        })?;
        receiver
            .recv()
            .map_err(|_| io::Error::other("workspace admission interrupted"))??;
        Ok(stream)
    }
}

fn await_grant(mut input: impl BufRead, waiting: impl FnOnce()) -> io::Result<impl BufRead> {
    let mut waiting = Some(waiting);
    loop {
        match next_event(&mut input)?.as_deref() {
            Some(groups::WAITING) => {
                if let Some(waiting) = waiting.take() {
                    waiting();
                }
            }
            Some(groups::GRANTED) => return Ok(input),
            _ => return Err(io::Error::other("workspace stream ended without a grant")),
        }
    }
}

#[test]
fn incomplete_ambiguous_or_unexpected_events_never_grant() {
    for bytes in [
        "data: waiting\n\n",
        "data: granted\n",
        "data: waiting\ndata: granted\n\n",
        "data: revoked\n\ndata: granted\n\n",
        "data: granted later\n\n",
        ": data: granted\n\n",
    ] {
        assert!(await_grant(bytes.as_bytes(), || {}).is_err());
    }
}

#[test]
fn a_queued_job_is_told_once_that_it_waits() {
    use std::cell::Cell;
    for (bytes, told) in [
        ("data: granted\n\n", 0),
        ("data: waiting\n\ndata: waiting\n\ndata: granted\n\n", 1),
    ] {
        let count = Cell::new(0);
        assert!(await_grant(bytes.as_bytes(), || count.set(count.get() + 1)).is_ok());
        assert_eq!(count.get(), told);
    }
}
