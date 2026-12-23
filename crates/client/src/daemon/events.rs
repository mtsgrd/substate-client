//! One replaceable machine connection. Cursors stay in State, so a ready
//! notification closes both the initial subscribe race and a reconnect gap.
use super::{Connection, Peer, State};
use crate::{
    live::{Binding, Live},
    state::Session,
    trace::Trace,
};
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use substate_client::remote::EventStream;
use substate_protocol::{SessionId, diagnostics::Event};

#[derive(Default)]
pub(super) struct Events {
    members: Vec<SessionId>,
    socket: Option<UnixStream>,
    stream: Option<EventStream>,
    pub retry: Option<Duration>,
    failures: u32,
}

impl Events {
    pub fn socket(&self) -> Option<&UnixStream> {
        self.socket.as_ref()
    }

    pub fn sync(
        &mut self,
        state: &State,
        service: &impl Connection,
        now: Duration,
    ) -> io::Result<()> {
        let members = state
            .sessions
            .values()
            .filter_map(|s| member(s, now))
            .map(|b| b.actor.session.clone())
            .collect::<Vec<_>>();
        if members != self.members {
            // Shut down the previous TLS socket before starting its replacement.
            *self = Self {
                members,
                ..Self::default()
            };
        }
        if self.members.is_empty() || self.socket.is_some() || self.retry.is_some_and(|at| at > now)
        {
            return Ok(());
        }
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        self.stream = service.subscribe(self.members.clone(), writer)?;
        self.socket = Some(reader);
        self.retry = None;
        Ok(())
    }

    pub fn receive(
        &mut self,
        peers: &mut [Peer],
        state: &mut State,
        live: &mut Live,
        trace: &mut Trace,
        now: Duration,
    ) -> io::Result<()> {
        let socket = self.socket.as_mut().expect("ready event socket");
        let mut changed = false;
        let mut buffer = [0; 4096];
        let closed = loop {
            match socket.read(&mut buffer) {
                Ok(0) => break true,
                Ok(n) if buffer[..n].contains(&EventStream::RESCAN) => {
                    signal(state, trace, now, Event::Gap);
                    live.stale(state);
                    // Expiry removes key subscriptions. Reinstall only an
                    // outstanding keyed wait, never replay a Take or Set.
                    for sub in peers.iter_mut().filter_map(|p| p.subscription.as_mut()) {
                        if std::mem::take(&mut sub.subscribed) {
                            sub.invalidated = true;
                        }
                    }
                    *self = Self::default();
                    return Ok(());
                }
                Ok(_) => changed = true,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break false,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        };
        if changed {
            invalidate(peers);
        }
        if closed {
            if self.failures == 0 {
                signal(state, trace, now, Event::Disconnected);
            }
            self.socket = None;
            self.stream = None;
            self.retry = Some(now + Duration::from_secs(1 << self.failures.min(5)));
            self.failures = self.failures.saturating_add(1);
        } else if changed && self.failures != 0 {
            self.failures = 0;
            signal(state, trace, now, Event::Reconnected);
            for watcher in live.observers() {
                let _ = watcher.request_rescan();
            }
        }
        Ok(())
    }
}

pub(super) fn invalidate(peers: &mut [Peer]) {
    for sub in peers
        .iter_mut()
        .filter_map(|peer| peer.subscription.as_mut())
    {
        sub.invalidated = true;
    }
}

/// The registration of a session the stream carries: active, reported and
/// not ending. Only these hear that the stream dropped or came back.
fn member(session: &Session, now: Duration) -> Option<&Binding> {
    session
        .binding
        .as_ref()
        .filter(|b| session.active(now) && b.ready() && !b.ending())
}

fn signal(state: &State, trace: &mut Trace, now: Duration, event: Event) {
    for (id, session) in &state.sessions {
        if member(session, now).is_some() {
            trace.event(event, now, Some(id), 0);
        }
    }
}
