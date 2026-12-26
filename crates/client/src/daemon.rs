mod calls;
mod comments;
mod deploys;
mod embedded;
mod events;
mod failures;
mod landings;
mod names;
mod shared;
use crate::{
    Action, Home, Reply, Request,
    live::Live,
    send,
    state::{Session, State},
    trace::Trace,
};
use calls::{Answer, Asker, Calls, ForPeer, Woken};
use comments::Comments;
use deploys::Deploys;
use events::Events;
use names::Names;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;
use substate_client::{
    fixture::{FakeService, Scenario},
    output,
    remote::{PAIRING_DENIED, Remote, UsageListener},
};
use substate_observation::Clash;
use substate_protocol::{
    Batch, Clock, Registration, Service, SessionId,
    comments::Heard,
    diagnostics::{Event, Mode},
    keys::{Operation, Record, watches},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

struct Peer {
    // Numbered as it connected, for its answers from the service to find it.
    id: u64,
    stream: UnixStream,
    input: Vec<u8>,
    deadline: Option<Duration>,
    subscription: Option<Subscription>,
    // Passive viewers never bind an advice cursor, renew a session or hold
    // a lease. Closing this fd also cancels a remote viewer after local end.
    viewer: Option<Viewer>,
}

struct Viewer {
    id: SessionId,
    guard: SessionId,
    graph_root: Option<PathBuf>,
}

struct Subscription {
    id: SessionId,
    action: Action,
    offered: Option<Batch>,
    // Removed names the offered wake tells of.
    names: BTreeSet<Clash>,
    // And the comments it shows.
    comments: Vec<Heard>,
    // And the news of failing tests.
    failures: Vec<u64>,
    first: bool,
    invalidated: bool,
    subscribed: bool,
    // The heard keys its subscription, under way, tells the service.
    telling: BTreeSet<String>,
    announced: Option<u64>,
    json: bool,
    labelled: bool,
    // Only names keys for the listener the session already has, and leaves.
    adds: bool,
}

impl Peer {
    fn new(stream: UnixStream, id: u64, now: Duration) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
        Ok(Self {
            id,
            stream,
            input: vec![],
            deadline: Some(now + REQUEST_TIMEOUT),
            subscription: None,
            viewer: None,
        })
    }

    fn notify(&self) -> bool {
        use std::io::Write;
        // A full socket already contains an unconsumed invalidation.
        match (&self.stream).write(&[1]) {
            Ok(1) => true,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => true,
            _ => false,
        }
    }

    // One read per readiness notification. A partial frame must not block
    // other waits or keep the daemon alive.
    fn read(&mut self) -> io::Result<Option<Request>> {
        let mut buf = [0; 8192];
        let n = self.stream.read(&mut buf)?;
        if n == 0 || self.input.len() + n > buf.len() {
            return Err(io::Error::other("closed or oversized request"));
        }
        self.input.extend_from_slice(&buf[..n]);
        if !self.input.ends_with(b"\n") {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&std::mem::take(
            &mut self.input,
        ))?))
    }

    // Input can arrive in time and wait unread while the daemon is busy.
    fn has_input(&self) -> bool {
        let mut fds = [PollFd::new(&self.stream, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default())).is_ok_and(|ready| ready > 0)
    }
}

/// The keys a printed wake told the session of, which ends its watches of
/// them. Advice and messages come without a watch, and a note rides along.
fn heard(batch: &Batch) -> impl Iterator<Item = String> {
    batch
        .keys
        .iter()
        .filter(|n| {
            n.kind == substate_protocol::keys::Kind::Changed
                && n.told.is_empty()
                && n.messages.is_empty()
                && substate_protocol::keys::validate_key(&n.key).is_ok()
        })
        .map(|n| n.key.clone())
}

impl Subscription {
    /// Whether this peer is the session's listener.
    fn waits(&self) -> bool {
        !self.adds && self.action.waits()
    }

    /// What this peer has still to ask of the service before it waits: its
    /// own key command, and for a listener, to end the watches of what the
    /// `session` heard.
    fn operation(&self, session: &Session) -> Option<Operation> {
        let heard = &session.heard;
        let tells = self.action.waits() && !heard.is_empty();
        match &self.action {
            Action::Keys(Operation::Subscribe { keys, once, .. }) if tells || !self.subscribed => {
                Some(Operation::Subscribe {
                    keys: keys.clone(),
                    heard: heard.iter().cloned().collect(),
                    read: session
                        .read
                        .iter()
                        .filter(|(key, _)| keys.iter().any(|name| watches(name, key)))
                        .cloned()
                        .collect(),
                    once: *once,
                })
            }
            Action::Keys(op) if !self.subscribed => Some(op.clone()),
            Action::Wait | Action::Codex if tells => Some(Operation::Subscribe {
                keys: vec![],
                heard: heard.iter().cloned().collect(),
                read: BTreeMap::new(),
                once: false,
            }),
            _ => None,
        }
    }

    fn closed(&self, live: &Live, stream: &UnixStream) {
        if let Some(error) = live.rejection(&self.id) {
            let _ = send(stream, &Reply::Error(error.into()));
        } else if matches!(self.action, Action::End | Action::Codex) {
            let _ = send(stream, &Reply::Done);
        } else if self.waits() {
            let _ = send(stream, &Reply::Ended);
        }
    }

    /// A wake as this listener asked for it.
    fn reply(&self, batch: &Batch, text: String) -> Reply {
        if self.json {
            // Advice and notes are told as words, not as a key's value.
            let named = |n: &&substate_protocol::keys::Notice| {
                n.kind == substate_protocol::keys::Kind::Changed
                    && n.told.is_empty()
                    && substate_protocol::keys::validate_key(&n.key).is_ok()
            };
            let keys: Vec<_> = batch
                .keys
                .iter()
                .filter(named)
                .map(|n| n.key.clone())
                .collect();
            let other = keys.len() < batch.keys.len()
                || !self.names.is_empty()
                || !self.comments.is_empty()
                || !self.failures.is_empty();
            Reply::Changed { keys, other, text }
        } else {
            Reply::Wake(text)
        }
    }

    // Some completes this poll and says whether to keep the peer connected.
    fn defer(&mut self, binding: &crate::live::Binding, stream: &UnixStream) -> Option<bool> {
        if binding.ending() && self.action != Action::End {
            if self.action == Action::Codex {
                let _ = send(stream, &Reply::Done);
            } else if self.waits() {
                let _ = send(stream, &Reply::Ended);
            }
            return Some(false);
        }
        if self.offered.is_some() {
            return Some(true);
        }
        if binding.offline() {
            if self.waits() {
                return Some(true);
            }
            let _ = send(stream, &Reply::Error("service unavailable".into()));
            return Some(false);
        }
        if self.action == Action::End {
            return Some(true);
        }
        if !binding.ready() && self.action != Action::Read {
            return Some(true);
        }
        None
    }
}

struct Daemon<'a, S> {
    scenario: Option<&'a Scenario>,
    live: Live,
    service: S,
    calls: Calls,
    names: Names,
    comments: Comments,
    deploys: Deploys,
    state: State,
    path: Option<PathBuf>,
    trace: Trace,
    // A running listener has keys it hasn't checked.
    added: bool,
}

// The registration a session's calls use: its binding's, or a fixture's.
fn registration(
    scenario: Option<&Scenario>,
    session: &Session,
    id: &SessionId,
) -> io::Result<Registration> {
    match &session.binding {
        Some(binding) => Ok(binding.actor.clone()),
        None => scenario
            .expect("a session without a binding is a fixture's")
            .actor(id)
            .map_err(io::Error::other),
    }
}

/// A wake its listener may have printed before is told again.
fn received(replay: bool) -> Event {
    if replay {
        Event::Replay
    } else {
        Event::Received
    }
}

impl<S: Connection> Daemon<'_, S> {
    fn save(&self) -> io::Result<()> {
        if let Some(path) = &self.path {
            self.state.save(path)?;
        }
        Ok(())
    }

    fn deadline(
        &self,
        peers: &[Peer],
        now: Duration,
        retry: Option<Duration>,
        exit: Option<Duration>,
    ) -> Option<Duration> {
        let refresh = if self.scenario.is_none() {
            self.live.deadline(&self.state, now)
        } else {
            None
        };
        // A peer's time stops while the service answers for its session,
        // and the answer wakes the daemon.
        peers
            .iter()
            .filter(|peer| !self.calling(peer))
            .filter_map(|peer| peer.deadline)
            .chain(refresh)
            .chain(retry)
            .chain(exit.map(|timeout| now + timeout))
            .chain(self.service.next_expiry().map(|left| now + left))
            .min()
    }

    /// A newer listener for a session takes over from the one it had, which
    /// ends saying so. Advice it was printing is offered again. A watch that
    /// `joins` leaves it running, to hear the keys the watch names.
    fn replace_wait(
        &mut self,
        peers: &mut Vec<Peer>,
        request: &Request,
        now: Duration,
    ) -> io::Result<()> {
        let Request::Session {
            id, action, joins, ..
        } = request
        else {
            return Ok(());
        };
        if !action.waits() || (*joins && matches!(action, Action::Keys(_))) {
            return Ok(());
        }
        let Some(index) = peers.iter().position(|peer| {
            peer.subscription
                .as_ref()
                .is_some_and(|sub| &sub.id == id && sub.waits())
        }) else {
            return Ok(());
        };
        let old = peers.swap_remove(index);
        self.close(&old, now)?;
        let _ = send(&old.stream, &Reply::Replaced);
        Ok(())
    }

    fn close(&mut self, peer: &Peer, now: Duration) -> io::Result<()> {
        if let Some(sub) = &peer.subscription
            && let Some(s) = self.state.sessions.get_mut(&sub.id)
        {
            if sub.waits() {
                s.waiting = false;
            }
            if let Some(batch) = &sub.offered {
                s.printing = false;
                if s.unconfirmed {
                    self.trace
                        .event(Event::OutputFailed, now, Some(&sub.id), batch.position);
                }
            }
            s.seen = Some(now);
            self.save()?;
        }
        Ok(())
    }

    fn acknowledge(
        &mut self,
        sub: &Subscription,
        request: Request,
        now: Duration,
    ) -> Result<Option<Reply>, &'static str> {
        let (Request::Printed, Some(batch)) = (request, &sub.offered) else {
            return Err("expected output confirmation");
        };
        let session = self
            .state
            .sessions
            .get_mut(&sub.id)
            .ok_or("session ended")?;
        session.cursor = batch.position;
        session.unconfirmed = false;
        deploys::printed(batch, &mut session.live);
        session.heard.extend(heard(batch));
        self.names.printed(&sub.id, sub.names.clone());
        comments::printed(session, sub.comments.clone());
        session.failures.extend(&sub.failures);
        if let Some(binding) = &mut session.binding {
            self.live.told(binding);
        }
        for key in batch.keys.iter().filter(|key| key.told.is_empty()) {
            self.trace
                .event(Event::Printed, now, Some(&sub.id), key.position);
        }
        for notice in batch.notices() {
            if notice.kind != substate_protocol::github::Kind::Landed {
                self.trace
                    .event(Event::Note, now, Some(&sub.id), notice.position);
            }
            self.trace
                .event(Event::Printed, now, Some(&sub.id), notice.position);
        }
        for signal in batch.signals() {
            let link = self.trace.printed(now, &sub.id, signal);
            let Some(binding) = &mut session.binding else {
                continue;
            };
            for (link, event) in self.live.printed(binding, signal, link) {
                self.trace.linked(event, now, Some(&sub.id), link);
            }
        }
        let route = if sub.action == Action::Read {
            Event::ReadDirect
        } else {
            Event::ReadWait
        };
        self.trace.event(route, now, Some(&sub.id), batch.position);
        self.trace
            .event(Event::Acknowledged, now, Some(&sub.id), batch.position);
        Ok(Some(Reply::Done))
    }

    fn session(
        &mut self,
        peer: &mut Peer,
        action: Action,
        id: SessionId,
        dir: PathBuf,
        fixture: bool,
        now: Duration,
    ) -> Result<Option<Reply>, &'static str> {
        if fixture != self.scenario.is_some() {
            return Err("use a separate SUBSTATE_HOME for scripted runs");
        }
        if let Action::StartWith(labels) = &action {
            labels.validate()?;
        }
        if let Action::Keys(op) = &action {
            if matches!(op, Operation::End) {
                return Err("internal key operation");
            }
            op.validate()?;
        }
        if let Some(scenario) = self.scenario {
            scenario.actor(&id)?;
            if action == Action::End {
                self.state.end(&id, now);
                self.trace
                    .event(Event::End, now, Some(&id), self.state.step as u64);
                return Ok(Some(Reply::Done));
            }
        } else {
            self.live.register(&mut self.state, &action, &id, &dir)?;
        }
        let session = self.state.register(&id);
        let begin = !session.active(now);
        // Any other listener has been replaced by now.
        let adds = session.waiting && matches!(action, Action::Keys(Operation::Subscribe { .. }));
        if action.waits() && !adds {
            if session.waiting {
                return Err("session already has a wait");
            }
            session.waiting = true;
            peer.deadline = None;
            self.names.asked = true;
        }
        session.seen = Some(now);
        if begin {
            let event = if fixture {
                Event::WatchStart
            } else {
                Event::Start
            };
            self.trace
                .event(event, now, Some(&id), self.state.step as u64);
        }
        if !action.starts() || !fixture {
            peer.subscription = Some(Subscription {
                id,
                action,
                offered: None,
                names: BTreeSet::new(),
                comments: vec![],
                failures: vec![],
                first: true,
                invalidated: true,
                subscribed: false,
                telling: BTreeSet::new(),
                announced: None,
                json: false,
                labelled: false,
                adds,
            });
            return Ok(None);
        }
        Ok(Some(Reply::Done))
    }

    // A name can be reused after End. Only the original registration may
    // receive its reminder. Looking it up never creates or refreshes it.
    fn watch_status(&self, id: &SessionId) -> Option<crate::listener::Status> {
        let session = self.state.sessions.get(id)?;
        let registration = match &session.binding {
            Some(binding) if !binding.ending() => binding.actor.session.clone(),
            None if self.scenario.is_some() => id.clone(),
            _ => return None,
        };
        Some(crate::listener::Status {
            registration,
            cursor: session.cursor,
            printing: session.printing,
            old_line: session
                .binding
                .as_ref()
                .and_then(|b| b.old_line())
                .map(str::to_owned),
        })
    }

    fn status(&self, now: Duration) -> Reply {
        let active = self
            .state
            .sessions
            .values()
            .filter(|s| s.active(now))
            .count();
        let waits: usize = self
            .state
            .sessions
            .values()
            .map(|s| usize::from(s.waiting))
            .sum();
        Reply::Text(format!(
            "running pid={} active={active} waits={waits} step={}\n",
            std::process::id(),
            self.state.step
        ))
    }

    fn reminder(
        &mut self,
        id: &SessionId,
        position: u64,
        event: Event,
        now: Duration,
    ) -> Result<(), &'static str> {
        if !matches!(
            event,
            Event::Queued
                | Event::QueueFailed
                | Event::Coalesced
                | Event::Consumed
                | Event::Dismissed
        ) {
            return Err("expected a reminder event");
        }
        if self.state.sessions.contains_key(id) {
            self.trace.event(event, now, Some(id), position);
        }
        Ok(())
    }

    fn local_status(
        &mut self,
        id: &SessionId,
        key: String,
        now: Duration,
    ) -> Result<Reply, &'static str> {
        crate::watch::validate_key(&key)?;
        let session = self
            .state
            .sessions
            .get(id)
            .filter(|s| s.active(now))
            .ok_or("inactive session")?;
        let binding = session
            .binding
            .as_ref()
            .filter(|b| b.ready())
            .ok_or("registration not ready")?;
        let records = self.service.keys(
            &binding.actor,
            Operation::State {
                key: Some(key.clone()),
            },
        )?;
        let record = match records.as_slice() {
            [] => None,
            [record] if record.key == key && record.version > 0 => Some(record),
            _ => return Err("invalid status response"),
        };
        let body = serde_json::to_string(&record).map_err(|_| "invalid status response")?;
        Ok(Reply::Text(body))
    }

    fn advance_fixture(&mut self, now: Duration) -> Result<(), &'static str> {
        let scenario = self.scenario.ok_or("fixture mode is disabled")?;
        let actor = scenario.next_actor(self.state.step)?;
        let session = self
            .state
            .sessions
            .get_mut(&actor.session)
            .filter(|s| s.active(now))
            .ok_or("start the next fixture session before advancing")?;
        let position = scenario.observe(&mut self.service, self.state.step)?;
        self.state.step += 1;
        session.seen = Some(now);
        self.trace
            .event(Event::Changed, now, Some(&actor.session), position);
        Ok(())
    }

    fn observe(
        &self,
        peer: &mut Peer,
        id: SessionId,
        guard: SessionId,
        checkout: (PathBuf, substate_protocol::RepositoryId),
        graph: bool,
    ) -> Result<Option<Reply>, &'static str> {
        if crate::live::Binding::worktree_session(&self.state, &id, &checkout)? != guard {
            return Err("session changed");
        }
        peer.stream
            .set_nonblocking(true)
            .map_err(|_| "cannot register viewer")?;
        peer.viewer = Some(Viewer {
            id,
            guard,
            graph_root: graph.then_some(checkout.0),
        });
        peer.deadline = None;
        if !peer.notify() {
            return Err("viewer disconnected");
        }
        Ok(None)
    }

    fn only_session(&self, checkout: &(PathBuf, substate_protocol::RepositoryId)) -> Reply {
        let session = crate::live::Binding::only_session(&self.state, checkout);
        Reply::Text(session.map_or_else(String::new, |id| id.0))
    }

    fn command(
        &mut self,
        peer: &mut Peer,
        request: Request,
        now: Duration,
    ) -> Result<Option<Reply>, &'static str> {
        if let Some(sub) = &mut peer.subscription {
            return self.acknowledge(sub, request, now);
        }
        match request {
            Request::Observe {
                graph,
                id,
                guard,
                checkout,
            } => {
                return self.observe(peer, id, guard, checkout, graph);
            }
            Request::LocalStatus {
                id,
                guard,
                checkout,
                key,
            } => {
                if self.path.is_some()
                    || crate::live::Binding::worktree_session(&self.state, &id, &checkout)? != guard
                {
                    return Err("expected the original local registration");
                }
                return self.local_status(&id, key, now).map(Some);
            }
            Request::Registration { id, checkout } => {
                let session = crate::live::Binding::worktree_session(&self.state, &id, &checkout)?;
                return Ok(Some(Reply::Text(session.0)));
            }
            Request::Own {
                checkout,
                own,
                agent,
            } => {
                return Ok(Some(self.own(&checkout, &own, &agent, now)));
            }
            Request::OnlySession { checkout } => return Ok(Some(self.only_session(&checkout))),
            Request::FileView {
                id,
                checkout,
                guard,
                path,
            } => {
                return self.file_view(&id, &guard, &checkout, &path, now);
            }
            Request::WatchStatus(id) => {
                let status = serde_json::to_string(&self.watch_status(&id))
                    .map_err(|_| "invalid watch status")?;
                return Ok(Some(Reply::Text(status)));
            }
            Request::Session {
                guard,
                action,
                id,
                dir,
                fixture,
                json,
                labelled,
                joins: _,
                said,
            } => {
                if let Some(expected) = guard
                    && !self
                        .watch_status(&id)
                        .is_some_and(|s| s.registration == expected)
                {
                    return Ok(Some(Reply::Done));
                }
                let reply = self.session(peer, action, id.clone(), dir, fixture, now);
                // Said of the session once the command itself is taken.
                if reply.is_ok() {
                    self.live.said(&mut self.state, &id, *said)?;
                }
                if let Some(subscription) = &mut peer.subscription {
                    subscription.json = json;
                    subscription.labelled = labelled;
                }
                return reply;
            }
            Request::Reminder {
                id,
                position,
                event,
            } => {
                self.reminder(&id, position, event, now)?;
            }
            Request::Advance => self.advance_fixture(now)?,
            Request::ForgetTitles => self.live.forget_titles(&mut self.state)?,
            Request::Compatibility => {
                return Ok(Some(Reply::Text(format!(
                    "{} {}",
                    crate::update::PROTOCOL,
                    env!("CARGO_PKG_VERSION")
                ))));
            }
            Request::Status => return Ok(Some(self.status(now))),
            Request::Diagnostics => return Ok(Some(self.diagnostics())),
            Request::Printed | Request::Stop => return Err("unexpected command"),
        }
        Ok(Some(Reply::Done))
    }

    fn diagnostics(&self) -> Reply {
        let mut bytes = vec![];
        self.trace.log.export(&mut bytes).expect("write to memory");
        Reply::Text(String::from_utf8(bytes).expect("JSON Lines"))
    }

    fn own(&self, checkout: &SessionId, own: &SessionId, agent: &str, now: Duration) -> Reply {
        let id = crate::live::Binding::own(&self.state, checkout, own, agent, now);
        Reply::Text(id.0.clone())
    }

    fn file_view(
        &self,
        id: &SessionId,
        guard: &SessionId,
        checkout: &(PathBuf, substate_protocol::RepositoryId),
        path: &str,
        now: Duration,
    ) -> Result<Option<Reply>, &'static str> {
        if crate::live::Binding::worktree_session(&self.state, id, checkout)? != *guard {
            return Err("session changed");
        }
        let view = self.live.file_view(&self.state, id, path, now)?;
        Ok(Some(Reply::FileView(view)))
    }

    fn deliver(
        &mut self,
        peer: &mut Peer,
        clock: &mut impl FnMut() -> Duration,
    ) -> io::Result<bool> {
        if let Some(viewer) = &peer.viewer {
            return Ok(self
                .watch_status(&viewer.id)
                .is_some_and(|s| s.registration == viewer.guard));
        }
        let Some(sub) = &mut peer.subscription else {
            return Ok(true);
        };
        let Some(session) = self.state.sessions.get_mut(&sub.id) else {
            sub.closed(&self.live, &peer.stream);
            return Ok(false);
        };
        // Keep the same waiter and live stream while Desktop finishes a turn.
        // Retract on a racing read, then offer again if printing failed.
        if let Some(position) = sub.announced
            && (session.printing || session.cursor >= position)
        {
            sub.announced = None;
            sub.invalidated = true;
            if send(&peer.stream, &Reply::Advice(None)).is_err() {
                return Ok(false);
            }
        }
        if let Some(binding) = &session.binding
            && let Some(keep) = sub.defer(binding, &peer.stream)
        {
            return Ok(keep);
        }
        let actor = registration(self.scenario, session, &sub.id)?;
        if let Some(binding) = &mut session.binding
            && binding.ready()
        {
            sub.first = false;
            // Retain a racing invalidation while another client completes
            // its print handshake.
            if !sub.invalidated || (session.printing && sub.waits()) {
                return Ok(true);
            }
            sub.invalidated = false;
        }
        if sub.announced.is_some() {
            return Ok(true);
        }
        if sub.action.starts() {
            let others = crate::live::Binding::beside(&self.state, &sub.id, clock());
            let reply = if others.is_empty() {
                Reply::Done
            } else {
                Reply::Text(output::beside(&sub.id.0, &others))
            };
            let _ = send(&peer.stream, &reply);
            return Ok(false);
        }
        // Keep explicit keys until this waiter exits. A new registration
        // after server expiry needs its subscription installed again.
        if let Some(op) = sub.operation(session) {
            if self.calls.busy(&actor) {
                sub.invalidated = true;
                return Ok(true);
            }
            sub.telling.clone_from(&session.heard);
            let number = peer.id;
            let records = self.calls.start(
                &mut self.service,
                &actor,
                move |service, actor| service.keys(actor, op),
                move |records| Answer::Peer(number, ForPeer::Records(records)),
            );
            return match records {
                Some(records) => self.executed(peer, records, clock),
                None => Ok(true),
            };
        }
        self.wake(peer, &actor, clock)
    }

    fn executed(
        &mut self,
        peer: &mut Peer,
        records: Result<Vec<Record>, &'static str>,
        clock: &mut impl FnMut() -> Duration,
    ) -> io::Result<bool> {
        let sub = peer.subscription.as_mut().expect("registered subscriber");
        let Some(session) = self.state.sessions.get_mut(&sub.id) else {
            sub.closed(&self.live, &peer.stream);
            return Ok(false);
        };
        let actor = registration(self.scenario, session, &sub.id)?;
        let read = match (&sub.action, &records) {
            (Action::Keys(Operation::State { key: Some(key) }), Ok(records)) => {
                records.iter().find(|record| record.key == *key).cloned()
            }
            _ => None,
        };
        // A plain watch only told the service what the session heard.
        let shown = |records: Vec<Record>| match &sub.action {
            Action::Keys(op) => shared::shown(op, &records, &actor.session),
            _ => None,
        };
        match records.map(shown) {
            Ok(None) => {
                sub.subscribed = true;
                let told = std::mem::take(&mut sub.telling);
                session.heard.retain(|key| !told.contains(key));
                self.save()?;
                if sub.adds {
                    self.added = true;
                    let _ = send(&peer.stream, &Reply::Added);
                    return Ok(false);
                }
            }
            Ok(Some(text)) => {
                if send(&peer.stream, &Reply::Text(text)).is_ok()
                    && let Some(record) = read
                {
                    session.has_read(&record);
                }
                return Ok(false);
            }
            Err("service unavailable") if sub.waits() => {
                sub.invalidated = true;
                if let Some(b) = &mut session.binding {
                    b.connection(false, clock(), &mut self.trace, &sub.id);
                }
                return Ok(true);
            }
            Err(message) => {
                let _ = send(&peer.stream, &Reply::Error(message.into()));
                return Ok(false);
            }
        }
        self.wake(peer, &actor, clock)
    }

    fn wake(
        &mut self,
        peer: &mut Peer,
        actor: &Registration,
        clock: &mut impl FnMut() -> Duration,
    ) -> io::Result<bool> {
        let sub = peer.subscription.as_mut().expect("registered subscriber");
        let session = self
            .state
            .sessions
            .get_mut(&sub.id)
            .expect("registered session");
        if session.printing {
            if sub.action == Action::Read && sub.offered.is_none() {
                let _ = send(
                    &peer.stream,
                    &Reply::Error("delivery already in progress".into()),
                );
                return Ok(false);
            }
            return Ok(true);
        }
        if self.calls.busy(actor) {
            sub.invalidated = true;
            return Ok(true);
        }
        let (after, number) = (session.cursor, peer.id);
        let near = Comments::ask(&self.live, session);
        let told = session.failures.clone();
        let woken = self.calls.start(
            &mut self.service,
            actor,
            move |service, actor| {
                let answer = service.comments(actor, near.clone());
                let heard = failures::confirm(service, actor, told);
                Woken {
                    batch: service.wait(actor, after),
                    near: (near, answer),
                    heard,
                }
            },
            move |woken| Answer::Peer(number, ForPeer::Batch(woken)),
        );
        match woken {
            Some(woken) => self.woken(peer, woken, clock),
            None => Ok(true),
        }
    }

    fn woken(
        &mut self,
        peer: &mut Peer,
        woken: Woken,
        clock: &mut impl FnMut() -> Duration,
    ) -> io::Result<bool> {
        let (result, (asked, answer)) = (woken.batch, woken.near);
        let sub = peer.subscription.as_mut().expect("registered subscriber");
        let Some(session) = self.state.sessions.get_mut(&sub.id) else {
            sub.closed(&self.live, &peer.stream);
            return Ok(false);
        };
        let id = &sub.id;
        // The call can be slow: time what follows from its answer.
        let now = clock();
        if let Some(b) = &mut session.binding {
            b.connection(result.is_ok(), now, &mut self.trace, id);
        }
        self.comments.answered(id, session, asked, answer);
        session.failures.retain(|id| !woken.heard.contains(id));
        let mut batch = match result {
            Ok(batch) => batch,
            Err(_) if sub.waits() => {
                sub.invalidated = true;
                return Ok(true);
            }
            Err(message) => {
                let _ = send(&peer.stream, &Reply::Error(message.into()));
                return Ok(false);
            }
        };
        let failures = failures::take(session, &mut batch, sub.action == Action::Codex);
        let replay = session.unconfirmed;
        let lookup = |event, values: output::hints::Values<'_>| {
            if sub.action == Action::Codex {
                return None;
            }
            crate::hints::event_text(&session.binding.as_ref()?.root, event, values)
        };
        let read = sub.action == Action::Read;
        let batch = batch.map(|mut b| {
            if let Some(binding) = &session.binding {
                self.deploys.hold(&mut b, &binding.root, &session.live);
                landings::drop_own(&mut b, |commit| {
                    substate_observation::contains(&binding.root, commit, "HEAD") == Some(true)
                });
            }
            b
        });
        let said = batch.and_then(|b| output::wake_with(b, replay, read, &lookup));
        // Desktop is only told where its unread advice ends, so it hears of
        // removed names when it reads.
        let root = session.binding.as_ref().map(|b| b.root.clone());
        sub.names = root
            .filter(|_| sub.action != Action::Codex)
            .map_or_else(BTreeSet::new, |root| self.names.news(id, &root));
        let news = self.comments.told(sub, &self.live, session);
        let wakes = !sub.names.is_empty() || news.wakes || failures.wakes;
        let alone = wakes || (read && !(news.text.is_empty() && failures.text.is_empty()));
        // On its own the news confirms nothing the service told.
        let said = said.or_else(|| {
            let nothing = Batch {
                position: session.cursor,
                ..Batch::default()
            };
            alone.then(|| (String::new(), nothing))
        });
        let Some((mut text, batch)) = said else {
            if read {
                self.trace
                    .event(Event::Silent, now, Some(id), session.cursor);
                let _ = send(&peer.stream, &Reply::Done);
                return Ok(false);
            }
            return Ok(true);
        };
        let session = &self.state.sessions[id];
        text.push_str(&names::said(&sub.names, &self.live, &self.state));
        text.push_str(&failures.text);
        text.push_str(&news.text);
        sub.failures = failures.heard;
        sub.comments = news.heard;
        if sub.labelled {
            // One listener for several sessions says which work each wake is for.
            let branch = session
                .binding
                .as_ref()
                .and_then(|b| self.live.branch(&b.root));
            text = output::for_session(branch, &id.0, &text);
        }
        let session = self.state.sessions.get_mut(id).expect("registered session");
        if session.expected.replace(batch.position) != Some(batch.position) {
            self.trace
                .event(Event::Expected, now, Some(id), batch.position);
        }
        if sub.action == Action::Codex {
            sub.announced = Some(batch.position);
            return Ok(send(&peer.stream, &Reply::Advice(sub.announced)).is_ok());
        }
        session.unconfirmed = true;
        session.printing = true;
        self.save()?;
        self.trace
            .event(received(replay), now, Some(id), batch.position);
        let reply = sub.reply(&batch, text);
        sub.offered = Some(batch);
        let sent = send(&peer.stream, &reply).is_ok();
        // Saving first can stall too, as a full flush to disk on macOS can
        // under load: a listener's whole time to confirm starts once the
        // wake has left.
        peer.deadline = Some(clock() + REQUEST_TIMEOUT);
        Ok(sent)
    }

    // Whether the service is answering a call for the peer's session.
    fn calling(&self, peer: &Peer) -> bool {
        let binding = peer
            .subscription
            .as_ref()
            .and_then(|sub| self.state.sessions.get(&sub.id)?.binding.as_ref());
        binding.is_some_and(|b| self.calls.busy(&b.actor))
    }
}

// Block until an IPC, observation or answer event, or the next
// service/lifetime deadline. Worktree readiness needs no periodic
// filesystem polling.
fn ready(
    listener: &UnixListener,
    peers: &[Peer],
    live: &Live,
    events: &Events,
    calls: &Calls,
    timeout: Option<Duration>,
) -> io::Result<Option<usize>> {
    let mut fds: Vec<_> = peers
        .iter()
        .map(|p| PollFd::new(&p.stream, PollFlags::IN))
        .collect();
    fds.push(PollFd::new(listener, PollFlags::IN));
    if let Some(socket) = events.socket() {
        fds.push(PollFd::new(socket, PollFlags::IN));
    }
    let inputs = fds.len();
    fds.push(PollFd::new(calls.socket(), PollFlags::IN));
    fds.extend(live.observers().map(|w| PollFd::new(w, PollFlags::IN)));
    let timeout = timeout.map(|d| Timespec::try_from(d).expect("bounded timeout"));
    match poll(&mut fds, timeout.as_ref()) {
        Err(rustix::io::Errno::INTR) => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => Ok(fds[..inputs].iter().position(|fd| !fd.revents().is_empty())),
    }
}

pub fn run(home: Home) -> io::Result<()> {
    // Use wall time only to carry evidence across process restarts.
    let clock = session_clock()?;
    if home.is_embedded() {
        serve(home, clock, None, Mode::SubstateOnly, |_| {
            Ok(embedded::Local::default())
        })
    } else if crate::fixture_mode()? {
        let scenario = Scenario::login();
        serve(home, clock, Some(&scenario), Mode::Fixture, |state| {
            FakeService::recover(&scenario, state.step)
        })
    } else {
        let mode = Mode::named(std::env::var("SUBSTATE_MODE").as_deref().ok());
        let run = substate_client::remote::cloud_run(home.path());
        serve(home, clock, None, mode, |state| {
            let remote = Remote::new()?;
            state.bind_repository(remote.repository_id())?;
            state.run = run;
            Ok(remote)
        })
    }
}

fn session_clock() -> io::Result<impl Fn() -> Duration> {
    let clock = Clock::start().map_err(io::Error::other)?;
    Ok(move || clock.now())
}

fn restore<'a, S: Service>(
    home: &Home,
    clock: &mut impl FnMut() -> Duration,
    scenario: Option<&'a Scenario>,
    mode: Mode,
    connect: impl FnOnce(&mut State) -> Result<S, &'static str>,
) -> io::Result<Daemon<'a, S>> {
    let started = clock();
    // A cursor only has meaning for the lifetime of its stream.
    let path = (!home.is_embedded()).then(|| home.checkpoint(scenario.is_some()));
    let mut state = match &path {
        Some(path) => State::load(path, scenario, started)?,
        None => State::fresh(None, started),
    };
    let service = connect(&mut state).map_err(io::Error::other)?;
    let calls = Calls::new()?;
    let mut daemon = Daemon {
        scenario,
        service,
        names: Names::new(calls.waker()),
        comments: Comments::default(),
        deploys: Deploys::default(),
        calls,
        state,
        path,
        trace: Trace::new(mode, started),
        live: Live::default(),
        added: false,
    };
    if scenario.is_none() && daemon.path.is_some() {
        daemon.trace.persist(home.path());
    }
    daemon.trace.begin(started);
    if daemon.path.as_ref().is_some_and(|p| p.exists()) {
        if scenario.is_none() {
            daemon.trace.event(Event::Restart, started, None, 0);
            for (id, session) in &mut daemon.state.sessions {
                if session.active(started) {
                    daemon
                        .trace
                        .event(Event::Gap, started, Some(id), session.cursor);
                    session.binding.as_mut().unwrap().recover();
                }
            }
        } else {
            daemon
                .trace
                .event(Event::Recovered, clock(), None, daemon.state.step as u64);
        }
    }

    Ok(daemon)
}

trait Connection: Service {
    fn notify_viewers(&mut self, _peers: &[Peer]) {}

    fn take_changes(&mut self) -> bool {
        false
    }

    /// Clear the keys whose time is up. A service elsewhere does its own.
    fn expire_keys(&mut self) {}

    /// How long until the next one's is.
    fn next_expiry(&self) -> Option<Duration> {
        None
    }

    fn listen_usage(&self, _: &Home) -> Option<UsageListener> {
        None
    }

    fn introduce(&self) {}

    fn pairing_denied(&self) -> bool {
        false
    }

    fn refusal(&self) -> &'static str {
        PAIRING_DENIED
    }

    /// A copy that calls from another thread, for a service outside this
    /// process: no session then waits on another's call.
    fn worker(&self) -> Option<Box<dyn Service + Send>> {
        None
    }

    fn subscribe(
        &self,
        _members: Vec<SessionId>,
        _sink: UnixStream,
    ) -> io::Result<Option<substate_client::remote::EventStream>> {
        unreachable!("fixture sessions have no remote bindings")
    }
}

impl Connection for FakeService<'_> {}

/// Try once, then again after each pause in seconds until it succeeds.
fn persist<E>(
    pauses: impl IntoIterator<Item = u64>,
    mut sleep: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Result<(), E>,
) {
    for pause in pauses {
        if attempt().is_ok() {
            return;
        }
        sleep(Duration::from_secs(pause));
    }
    let _ = attempt();
}

impl Connection for Remote {
    // On its own thread: no session waits for it. Every session reconnects
    // as the daemon starts, so a busy service may refuse the first attempts.
    fn introduce(&self) {
        let remote = self.clone();
        let _ = std::thread::Builder::new()
            .spawn(move || persist([2, 10, 60, 300], std::thread::sleep, || remote.introduce()));
    }

    fn listen_usage(&self, home: &Home) -> Option<UsageListener> {
        UsageListener::start(home.path(), self)
    }

    fn subscribe(
        &self,
        members: Vec<SessionId>,
        sink: UnixStream,
    ) -> io::Result<Option<substate_client::remote::EventStream>> {
        Remote::subscribe(self, members, sink, crate::update::released).map(Some)
    }

    fn pairing_denied(&self) -> bool {
        Remote::pairing_denied(self)
    }

    fn refusal(&self) -> &'static str {
        Remote::refusal(self)
    }

    fn worker(&self) -> Option<Box<dyn Service + Send>> {
        Some(Box::new(self.clone()))
    }
}

fn deliver_pending(
    daemon: &mut Daemon<'_, impl Connection>,
    peers: &mut Vec<Peer>,
    clock: &mut impl FnMut() -> Duration,
) -> io::Result<bool> {
    for index in (0..peers.len()).rev() {
        if daemon.service.pairing_denied() {
            break;
        }
        // A tick or another peer's delivery can take a while.
        let now = clock();
        let peer = &mut peers[index];
        // Deliver what is ready before holding a peer to its deadline, and
        // read what it sent. The service's time to answer for its session
        // is not the peer's.
        let keep = daemon.deliver(peer, clock)?;
        let expired =
            peer.deadline.is_some_and(|t| t <= now) && !peer.has_input() && !daemon.calling(peer);
        if !keep || expired {
            daemon.close(&peers.swap_remove(index), now)?;
        }
    }
    if !daemon.service.pairing_denied() {
        return Ok(true);
    }
    // Preserve registrations and cursors, but never reopen these watches on
    // restart merely because a now-rejected waiter was recently active.
    daemon.state.sessions.retain(|_, session| {
        session.seen = None;
        !session
            .binding
            .as_ref()
            .is_some_and(crate::live::Binding::ending)
    });
    daemon.save()?;
    let error = Reply::Error(daemon.service.refusal().into());
    for peer in peers {
        let _ = send(&peer.stream, &error);
    }
    Ok(false)
}

fn tick(
    daemon: &mut Daemon<'_, impl Connection>,
    peers: &mut [Peer],
    now: Duration,
) -> io::Result<()> {
    if daemon.scenario.is_some() {
        return Ok(());
    }
    if daemon.path.is_none() {
        // Memory has no external expiry worker. Retire the last report
        // before Live drops the observation when activity evidence lapses.
        for session in daemon.state.sessions.values().filter(|s| !s.active(now)) {
            if let Some(binding) = &session.binding
                && binding.ready()
                && !binding.ending()
            {
                daemon
                    .service
                    .keys(&binding.actor, Operation::End)
                    .map_err(io::Error::other)?;
            }
        }
    }
    let mut calls = Asker {
        service: &mut daemon.service,
        calls: &mut daemon.calls,
    };
    if daemon
        .live
        .tick(&mut daemon.state, &mut calls, &mut daemon.trace, now)
    {
        daemon.save()?;
    }
    if daemon.names.tick(&daemon.live, &daemon.state) {
        events::invalidate(peers);
    }
    daemon.comments.moved(&daemon.live, &daemon.state, peers);
    // Graph viewers must rediscover after HEAD moves even when no
    // publisher changes a status. Reuse this registration's Git observer.
    for peer in peers.iter() {
        if let Some(root) = peer.viewer.as_ref().and_then(|v| v.graph_root.as_ref())
            && daemon.live.changed(root)
        {
            peer.notify();
        }
    }
    daemon.service.expire_keys();
    daemon.service.notify_viewers(peers);
    if daemon.service.take_changes() {
        events::invalidate(peers);
    }
    Ok(())
}

// Act on what the service has answered since the last pass.
fn answered(
    daemon: &mut Daemon<'_, impl Connection>,
    peers: &mut Vec<Peer>,
    clock: &mut impl FnMut() -> Duration,
) -> io::Result<()> {
    for done in daemon.calls.finished() {
        let (number, answer) = match done.answer {
            // A call that panicked has nothing to act on.
            None => continue,
            Some(Answer::Binding(answer)) => {
                let (state, trace) = (&mut daemon.state, &mut daemon.trace);
                if daemon
                    .live
                    .answer(state, &done.registration, answer, trace, clock())
                {
                    daemon.save()?;
                }
                continue;
            }
            Some(Answer::Peer(number, answer)) => (number, answer),
        };
        // A peer that has gone takes no answer.
        let Some(index) = peers.iter().position(|peer| peer.id == number) else {
            continue;
        };
        let peer = &mut peers[index];
        let keep = match answer {
            ForPeer::Batch(woken) => daemon.woken(peer, woken, clock)?,
            ForPeer::Records(records) => daemon.executed(peer, records, clock)?,
        };
        if !keep {
            let now = clock();
            daemon.close(&peers.swap_remove(index), now)?;
        }
    }
    Ok(())
}

// The daemon waits for the calls out before it stops, so that every
// request read before then is answered.
fn finish_calls(
    daemon: &mut Daemon<'_, impl Connection>,
    peers: &mut Vec<Peer>,
    clock: &mut impl FnMut() -> Duration,
) -> io::Result<()> {
    while daemon.calls.any() {
        let mut fds = [PollFd::new(daemon.calls.socket(), PollFlags::IN)];
        match poll(&mut fds, None) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        answered(daemon, peers, clock)?;
    }
    Ok(())
}

fn accept(
    listener: &UnixListener,
    peers: &mut Vec<Peer>,
    accepted: &mut u64,
    now: Duration,
) -> io::Result<()> {
    match listener.accept() {
        Ok((stream, _)) => {
            *accepted += 1;
            // A client can disconnect before setup. On macOS setting
            // a write timeout then fails with EINVAL for this peer.
            if let Ok(peer) = Peer::new(stream, *accepted, now) {
                peers.push(peer);
            }
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock
                    | io::ErrorKind::Interrupted
                    | io::ErrorKind::ConnectionAborted
            ) => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

fn serve<S: Connection>(
    home: Home,
    mut clock: impl FnMut() -> Duration,
    scenario: Option<&Scenario>,
    mode: Mode,
    connect: impl FnOnce(&mut State) -> Result<S, &'static str>,
) -> io::Result<()> {
    let bound = home.bind()?;
    let mut daemon = restore(&home, &mut clock, scenario, mode, connect)?;
    let usage = daemon.service.listen_usage(&home);
    daemon.service.introduce();
    let mut peers: Vec<Peer> = vec![];
    let mut accepted = 0;
    let mut events = Events::default();
    loop {
        answered(&mut daemon, &mut peers, &mut clock)?;
        let now = clock();
        tick(&mut daemon, &mut peers, now)?;
        if !deliver_pending(&mut daemon, &mut peers, &mut clock)? {
            return Ok(());
        }
        if std::mem::take(&mut daemon.added) {
            // The keys may already hold something its listener should hear.
            events::invalidate(&mut peers);
            continue;
        }
        if !home.is_embedded() {
            events.sync(&daemon.state, &daemon.service, now)?;
        } else if daemon.service.take_changes() {
            // A key command may have run after its waiter was checked.
            events::invalidate(&mut peers);
            continue;
        }
        let exit = daemon.state.until_exit(now);
        if exit == Some(Duration::ZERO) {
            daemon.trace.event(Event::IdleExit, now, None, 0);
            finish_calls(&mut daemon, &mut peers, &mut clock)?;
            daemon.save()?;
            return Ok(());
        }
        let deadline = daemon.deadline(&peers, now, events.retry, exit);
        let Some(index) = ready(
            &bound.listener,
            &peers,
            &daemon.live,
            &events,
            &daemon.calls,
            deadline.map(|t| t.saturating_sub(clock())),
        )?
        else {
            continue;
        };
        let now = clock();
        if index > peers.len() {
            events.receive(
                &mut peers,
                &mut daemon.state,
                &mut daemon.live,
                &mut daemon.trace,
                now,
            )?;
            continue;
        }
        if index == peers.len() {
            accept(&bound.listener, &mut peers, &mut accepted, now)?;
            continue;
        }
        let mut peer = peers.swap_remove(index);
        // Passive sockets only carry daemon-to-viewer invalidations.
        if peer.viewer.is_some() {
            continue;
        }
        let reply = match peer.read() {
            Ok(Some(Request::Stop)) if peer.subscription.is_none() => {
                finish_calls(&mut daemon, &mut peers, &mut clock)?;
                daemon.save()?;
                drop(usage);
                drop(bound);
                return send(&peer.stream, &Reply::Done);
            }
            Ok(Some(request)) => {
                daemon.replace_wait(&mut peers, &request, now)?;
                // Acknowledgments are saved on close with the wait's final evidence.
                let persist = matches!(request, Request::Session { .. } | Request::Advance);
                match daemon.command(&mut peer, request, now) {
                    Ok(reply) => {
                        if persist {
                            daemon.save()?;
                        }
                        reply
                    }
                    Err(message) => Some(Reply::Error(message.into())),
                }
            }
            Ok(None) => None,
            Err(_) => {
                daemon.close(&peer, now)?;
                continue;
            }
        };
        if let Some(reply) = reply {
            daemon.close(&peer, now)?;
            let _ = send(&peer.stream, &reply);
        } else {
            // What the daemon itself took over the request, such as finding
            // the worktree's files on a busy computer, isn't the peer's time.
            if peer.subscription.is_some() && peer.deadline.is_some() {
                peer.deadline = Some(clock() + REQUEST_TIMEOUT);
            }
            peers.push(peer);
        }
    }
}

/// When a daemon starts again, well after the grace of its last session.
#[cfg(test)]
const RESTART: Duration = Duration::from_secs(3600);

/// The home a daemon left, whose first session had heard three steps and
/// was waiting. No socket of that daemon is still live.
#[cfg(test)]
fn left(dir: &std::path::Path, scenario: &Scenario) -> io::Result<Home> {
    let home = Home::open(dir.join("home"))?;
    let path = home.checkpoint(true);
    let mut state = State::load(&path, Some(scenario), Duration::ZERO)?;
    let session = state.register(&scenario.sessions[0]);
    session.cursor = 3;
    session.waiting = true;
    session.seen = Some(Duration::ZERO);
    state.step = 3;
    state.save(&path)?;
    Ok(home)
}

#[test]
fn a_restart_takes_no_session_to_be_waiting_still() -> io::Result<()> {
    let (dir, scenario) = (tempfile::tempdir()?, Scenario::login());
    let path = left(dir.path(), &scenario)?.checkpoint(true);
    let state = State::load(&path, Some(&scenario), RESTART)?;
    let exit = Some(substate_client::IDLE_TIMEOUT);
    assert!(!state.sessions[&scenario.sessions[0]].waiting);
    assert_eq!(state.until_exit(RESTART), exit);
    Ok(())
}

/// Serves this home until nothing has happened for the idle timeout, and
/// gives what it left. Time goes on without sleeping.
#[cfg(test)]
fn idled(home: Home, scenario: &Scenario) -> io::Result<(State, Duration)> {
    let path = home.checkpoint(true);
    let end = RESTART + substate_client::IDLE_TIMEOUT;
    let mut times = [RESTART].into_iter().chain(std::iter::repeat(end));
    let clock = || times.next().unwrap_or(end);
    let recover = |state: &mut State| FakeService::recover(scenario, state.step);
    serve(home, clock, Some(scenario), Mode::Fixture, recover)?;
    Ok((State::load(&path, Some(scenario), end)?, end))
}

#[test]
fn a_daemon_exits_cleanly_after_the_idle_timeout() -> io::Result<()> {
    let (dir, scenario) = (tempfile::tempdir()?, Scenario::login());
    let home = left(dir.path(), &scenario)?;
    let (state, end) = idled(home, &scenario)?;
    let session = &state.sessions[&scenario.sessions[0]];
    assert_eq!((session.cursor, session.active(end)), (3, false));
    assert!(!dir.path().join("home/daemon.sock").exists());
    Ok(())
}

#[cfg(test)]
mod tests;
