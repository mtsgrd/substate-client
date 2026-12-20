mod embedded;
mod events;
mod shared;
use crate::{Action, Home, Reply, Request, live::Live, send, state::State, trace::Trace};
use events::Events;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::io::{self, Read};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};
use substate_client::{
    behavior::Link,
    fixture::{FakeService, Scenario},
    output,
    remote::{PAIRING_DENIED, Remote, UsageListener},
};
use substate_protocol::{
    Batch, Service, SessionId,
    diagnostics::{Event, Mode},
    keys::{self, Operation},
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

struct Peer {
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
    queued: bool,
    lease: Option<Link>,
    checking: bool,
    first: bool,
    invalidated: bool,
    subscribed: bool,
    announced: Option<u64>,
}

impl Peer {
    fn new(stream: UnixStream, now: Duration) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
        Ok(Self {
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
}

impl Subscription {
    fn closed(&self, live: &Live, stream: &UnixStream) {
        if let Some(error) = live.rejection(&self.id) {
            let _ = send(stream, &Reply::Error(error.into()));
        } else if matches!(self.action, Action::End | Action::Peek | Action::Codex) {
            let _ = send(stream, &Reply::Done);
        }
    }

    // Some completes this poll and says whether to keep the peer connected.
    fn defer(&mut self, binding: &crate::live::Binding, stream: &UnixStream) -> Option<bool> {
        if binding.ending() && self.action != Action::End {
            if matches!(self.action, Action::Peek | Action::Codex) {
                let _ = send(stream, &Reply::Done);
            }
            return Some(false);
        }
        if self.offered.is_some() || self.checking {
            return Some(true);
        }
        if binding.offline() {
            if self.action.blocks() {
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
    state: State,
    path: Option<PathBuf>,
    trace: Trace,
}

impl<S: Service> Daemon<'_, S> {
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
        let checks = peers.iter().filter_map(|peer| {
            let sub = peer.subscription.as_ref()?;
            if !sub.action.blocks() || sub.checking || sub.offered.is_some() {
                return None;
            }
            let binding = self.state.sessions.get(&sub.id)?.binding.as_ref()?;
            if !binding.ready() || binding.offline() || binding.ending() {
                return None;
            }
            binding.renew_at()
        });
        peers
            .iter()
            .filter_map(|peer| peer.deadline)
            .chain(refresh)
            .chain(retry)
            .chain(checks)
            .chain(exit.map(|timeout| now + timeout))
            .min()
    }

    fn close(&mut self, peer: &Peer, now: Duration) -> io::Result<()> {
        if let Some(sub) = &peer.subscription
            && let Some(s) = self.state.sessions.get_mut(&sub.id)
        {
            if sub.action.waits() {
                s.waiting = false;
            }
            if let Action::Keys(Operation::Take {
                key, wait: true, ..
            }) = &sub.action
            {
                s.taking.remove(key);
                // The CLI exited before it received a grant. Do not leave a
                // ghost in the queue, even if it just reached the front.
                if sub.queued
                    && let Some(b) = &mut s.binding
                    && !b.ending()
                {
                    if let Some(link) = sub.lease {
                        self.trace
                            .linked(Event::LeaseCancelled, now, Some(&sub.id), link);
                    }
                    let _ = self
                        .service
                        .keys(&b.actor, Operation::Release { key: key.clone() });
                }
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
        for route in &batch.routes {
            if !route.reason.wakes() {
                self.trace
                    .event(Event::Note, now, Some(&sub.id), route.position);
            }
            self.trace
                .event(Event::Printed, now, Some(&sub.id), route.position);
        }
        for key in &batch.keys {
            self.trace
                .event(Event::Printed, now, Some(&sub.id), key.position);
            if key.kind == keys::Kind::Lost {
                self.trace
                    .event(Event::LeaseLost, now, Some(&sub.id), key.position);
            }
        }
        for notice in &batch.notices {
            if !notice.wake {
                self.trace
                    .event(Event::Note, now, Some(&sub.id), notice.position);
            }
            self.trace
                .event(Event::Printed, now, Some(&sub.id), notice.position);
        }
        for signal in &batch.signals {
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
            if matches!(op, Operation::Renew | Operation::End) {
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
        if action.waits() {
            if session.waiting {
                return Err("session already has a wait");
            }
            session.waiting = true;
        }
        if let Action::Keys(Operation::Take {
            key, wait: true, ..
        }) = &action
            && !session.taking.insert(key.clone())
        {
            return Err("session is already waiting for this lease");
        }
        if action.blocks() {
            peer.deadline = None;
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
                queued: false,
                lease: None,
                checking: false,
                first: true,
                invalidated: true,
                subscribed: false,
                announced: None,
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
            .map(|s| usize::from(s.waiting) + s.taking.len())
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
        crate::watch::named_key(&key)?;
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

    fn subscription_command(
        &mut self,
        sub: &mut Subscription,
        deadline: &mut Option<Duration>,
        request: Request,
        now: Duration,
    ) -> Result<Option<Reply>, &'static str> {
        if sub.checking && matches!(request, Request::Active) {
            let session = self
                .state
                .sessions
                .get_mut(&sub.id)
                .ok_or("session ended")?;
            let binding = session
                .binding
                .as_mut()
                .filter(|b| !b.ending())
                .ok_or("session ended")?;
            binding.renew(&mut self.service, now, &session.taking);
            sub.checking = false;
            *deadline = None;
            return Ok(None);
        }
        self.acknowledge(sub, request, now)
    }

    fn observe(
        &self,
        peer: &mut Peer,
        id: SessionId,
        guard: SessionId,
        checkout: (PathBuf, substate_protocol::RepositoryId),
        graph: bool,
    ) -> Result<Option<Reply>, &'static str> {
        if crate::live::Binding::public_session(&self.state, &id, &checkout)? != guard {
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

    fn command(
        &mut self,
        peer: &mut Peer,
        request: Request,
        now: Duration,
    ) -> Result<Option<Reply>, &'static str> {
        if let Some(sub) = &mut peer.subscription {
            return self.subscription_command(sub, &mut peer.deadline, request, now);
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
                    || crate::live::Binding::public_session(&self.state, &id, &checkout)? != guard
                {
                    return Err("expected the original local registration");
                }
                return self.local_status(&id, key, now).map(Some);
            }
            Request::PublicRegistration { id, checkout } => {
                let session = crate::live::Binding::public_session(&self.state, &id, &checkout)?;
                return Ok(Some(Reply::Text(session.0)));
            }
            Request::FileView {
                id,
                checkout,
                guard,
                path,
            } => {
                if crate::live::Binding::public_session(&self.state, &id, &checkout)? != guard {
                    return Err("session changed");
                }
                let view = self.live.file_view(&self.state, &id, &path, now)?;
                return Ok(Some(Reply::FileView(view)));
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
            } => {
                if let Some(expected) = guard
                    && !self
                        .watch_status(&id)
                        .is_some_and(|s| s.registration == expected)
                {
                    return Ok(Some(Reply::Done));
                }
                return self.session(peer, action, id, dir, fixture, now);
            }
            Request::Reminder {
                id,
                position,
                event,
            } => {
                self.reminder(&id, position, event, now)?;
            }
            Request::Advance => self.advance_fixture(now)?,
            Request::Compatibility => {
                return Ok(Some(Reply::Text(format!(
                    "{} {}",
                    crate::update::PROTOCOL,
                    env!("CARGO_PKG_VERSION")
                ))));
            }
            Request::Status => return Ok(Some(self.status(now))),
            Request::Diagnostics => {
                let mut bytes = vec![];
                self.trace.log.export(&mut bytes).expect("write to memory");
                return Ok(Some(Reply::Text(
                    String::from_utf8(bytes).expect("JSON Lines"),
                )));
            }
            Request::Active | Request::Printed | Request::Stop => return Err("unexpected command"),
        }
        Ok(Some(Reply::Done))
    }

    fn deliver(&mut self, peer: &mut Peer, now: Duration) -> io::Result<bool> {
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
        let actor = match &session.binding {
            Some(binding) => binding.actor.clone(),
            None => self
                .scenario
                .unwrap()
                .actor(&sub.id)
                .map_err(io::Error::other)?,
        };
        if let Some(binding) = &mut session.binding
            && binding.ready()
        {
            if std::mem::take(&mut sub.first) {
                binding.renew(&mut self.service, now, &session.taking);
            } else if binding.renew_at().is_some_and(|at| at <= now) {
                // A socket alone does not prove that the CLI is still running.
                // Ask its process for fresh evidence before extending a term.
                sub.checking = true;
                peer.deadline = Some(now + REQUEST_TIMEOUT);
                return Ok(send(&peer.stream, &Reply::CheckActivity).is_ok());
            }
            // Lease evidence has its own deadline. It is not a reason to
            // reread advice or queue state. Retain a racing invalidation
            // while another client completes its print handshake.
            if !sub.invalidated || (session.printing && sub.action.waits()) {
                return Ok(true);
            }
            sub.invalidated = false;
        }
        if sub.announced.is_some() {
            return Ok(true);
        }
        if sub.action.starts() {
            let _ = send(&peer.stream, &Reply::Done);
            return Ok(false);
        }
        // Keep explicit keys until this waiter exits. A new registration
        // after server expiry needs its subscription installed again.
        if !sub.subscribed && matches!(sub.action, Action::Repository(_) | Action::Keys(_)) {
            let result = shared::execute(&mut self.service, &actor, session.binding.as_mut(), sub);
            if let Action::Keys(Operation::Take { .. }) = &sub.action {
                let event = match result {
                    Ok(None) if sub.lease.is_some() => None,
                    Ok(None) => Some(Event::LeaseQueued),
                    Ok(Some(_)) => Some(Event::LeaseGranted),
                    Err(_) => Some(Event::LeaseRefused),
                };
                if let Some(event) = event {
                    let link = *sub.lease.get_or_insert_with(|| self.trace.link(0));
                    self.trace.linked(event, now, Some(&sub.id), link);
                }
            }
            match result {
                Ok(None) if sub.queued => return Ok(true),
                Ok(None) => sub.subscribed = true,
                Ok(Some(text)) => {
                    if send(&peer.stream, &Reply::Text(text)).is_ok() {
                        sub.queued = false;
                    }
                    return Ok(false);
                }
                Err("service unavailable") if sub.queued || sub.action.waits() => {
                    sub.invalidated = true;
                    if let Some(b) = &mut session.binding {
                        b.connection(false, now, &mut self.trace, &sub.id);
                    }
                    return Ok(true);
                }
                Err(message) => {
                    let error = shared::error(&sub.action, message);
                    let _ = send(&peer.stream, &Reply::Error(error));
                    return Ok(false);
                }
            }
        }
        self.wake(peer, &actor, now)
    }

    fn wake(
        &mut self,
        peer: &mut Peer,
        actor: &substate_protocol::Registration,
        now: Duration,
    ) -> io::Result<bool> {
        let sub = peer.subscription.as_mut().expect("registered subscriber");
        let session = self
            .state
            .sessions
            .get_mut(&sub.id)
            .expect("registered session");
        let id = &sub.id;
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
        let result = self.service.wait(actor, session.cursor);
        if let Some(b) = &mut session.binding {
            b.connection(result.is_ok(), now, &mut self.trace, id);
        }
        let batch = match result {
            Ok(batch) => batch,
            Err(_) if sub.action.blocks() => {
                sub.invalidated = true;
                return Ok(true);
            }
            Err(message) => {
                let _ = send(&peer.stream, &Reply::Error(message.into()));
                return Ok(false);
            }
        };
        let replay = session.unconfirmed;
        let lookup = |event, values: output::hints::Values<'_>| {
            if matches!(sub.action, Action::Peek | Action::Codex) {
                return None;
            }
            crate::hints::event_text(&session.binding.as_ref()?.root, event, values)
        };
        let Some((text, batch)) = batch.and_then(|b| output::wake_with(b, replay, &lookup)) else {
            if sub.action == Action::Read {
                self.trace
                    .event(Event::Silent, now, Some(id), session.cursor);
                let _ = send(&peer.stream, &Reply::Done);
                return Ok(false);
            }
            return Ok(true);
        };
        if session.expected.replace(batch.position) != Some(batch.position) {
            self.trace
                .event(Event::Expected, now, Some(id), batch.position);
        }
        if sub.action == Action::Codex {
            sub.announced = Some(batch.position);
            return Ok(send(&peer.stream, &Reply::Advice(sub.announced)).is_ok());
        }
        if sub.action == Action::Peek {
            let _ = send(&peer.stream, &Reply::Text(format!("{}\n", batch.position)));
            return Ok(false);
        }
        session.unconfirmed = true;
        session.printing = true;
        self.save()?;
        self.trace.event(
            if replay {
                Event::Replay
            } else {
                Event::Received
            },
            now,
            Some(id),
            batch.position,
        );
        sub.offered = Some(batch);
        let sent = send(&peer.stream, &Reply::Wake(text)).is_ok();
        peer.deadline = Some(now + REQUEST_TIMEOUT);
        Ok(sent)
    }
}

// Block until an IPC or observation event, or the next service/lifetime
// deadline. Worktree readiness needs no periodic filesystem polling.
fn ready(
    listener: &UnixListener,
    peers: &[Peer],
    live: &Live,
    events: &Events,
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
        serve(home, clock, None, mode, |state| {
            let remote = Remote::new()?;
            state.bind_repository(remote.repository_id())?;
            Ok(remote)
        })
    }
}

fn session_clock() -> io::Result<impl Fn() -> Duration> {
    let started = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let start = Instant::now();
    Ok(move || started + start.elapsed())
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
    let mut daemon = Daemon {
        scenario,
        service,
        state,
        path,
        trace: Trace::new(mode, started),
        live: Live::default(),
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
        }
        if scenario.is_some() {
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

    fn listen_usage(&self, _: &Home) -> Option<UsageListener> {
        None
    }

    fn pairing_denied(&self) -> bool;
    fn subscribe(
        &self,
        _members: Vec<SessionId>,
        _sink: UnixStream,
    ) -> io::Result<Option<substate_client::remote::EventStream>> {
        unreachable!("fixture sessions have no remote bindings")
    }
}

impl Connection for FakeService<'_> {
    fn pairing_denied(&self) -> bool {
        false
    }
}

impl Connection for Remote {
    fn listen_usage(&self, home: &Home) -> Option<UsageListener> {
        UsageListener::start(home.path(), self)
    }

    fn subscribe(
        &self,
        members: Vec<SessionId>,
        sink: UnixStream,
    ) -> io::Result<Option<substate_client::remote::EventStream>> {
        Remote::subscribe(self, members, sink).map(Some)
    }

    fn pairing_denied(&self) -> bool {
        Remote::pairing_denied(self)
    }
}

fn deliver_pending(
    daemon: &mut Daemon<'_, impl Connection>,
    peers: &mut Vec<Peer>,
    now: Duration,
) -> io::Result<bool> {
    for index in (0..peers.len()).rev() {
        if daemon.service.pairing_denied() {
            break;
        }
        let peer = &mut peers[index];
        if peer.deadline.is_some_and(|t| t <= now) || !daemon.deliver(peer, now)? {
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
    let error = Reply::Error(PAIRING_DENIED.into());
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
    if daemon.live.tick(
        &mut daemon.state,
        &mut daemon.service,
        &mut daemon.trace,
        now,
    ) {
        daemon.save()?;
    }
    // Graph viewers must rediscover after HEAD moves even when no
    // publisher changes a status. Reuse this registration's Git observer.
    for peer in peers.iter() {
        if let Some(root) = peer.viewer.as_ref().and_then(|v| v.graph_root.as_ref())
            && daemon.live.changed(root)
        {
            peer.notify();
        }
    }
    daemon.service.notify_viewers(peers);
    if daemon.service.take_changes() {
        events::invalidate(peers);
    }
    Ok(())
}

fn accept(listener: &UnixListener, peers: &mut Vec<Peer>, now: Duration) -> io::Result<()> {
    match listener.accept() {
        Ok((stream, _)) => {
            // A client can disconnect before setup. On macOS setting
            // a write timeout then fails with EINVAL for this peer.
            if let Ok(peer) = Peer::new(stream, now) {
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
    let mut peers: Vec<Peer> = vec![];
    let mut events = Events::default();
    loop {
        let now = clock();
        tick(&mut daemon, &mut peers, now)?;
        if !deliver_pending(&mut daemon, &mut peers, now)? {
            return Ok(());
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
            daemon.save()?;
            return Ok(());
        }
        let deadline = daemon.deadline(&peers, now, events.retry, exit);
        let Some(index) = ready(
            &bound.listener,
            &peers,
            &daemon.live,
            &events,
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
            accept(&bound.listener, &mut peers, now)?;
            continue;
        }
        let mut peer = peers.swap_remove(index);
        // Passive sockets only carry daemon-to-viewer invalidations.
        if peer.viewer.is_some() {
            continue;
        }
        let reply = match peer.read() {
            Ok(Some(Request::Stop)) if peer.subscription.is_none() => {
                daemon.save()?;
                drop(usage);
                drop(bound);
                return send(&peer.stream, &Reply::Done);
            }
            Ok(Some(request)) => {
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
            peers.push(peer);
        }
    }
}

#[test]
fn restart_rechecks_evidence_and_exits_cleanly_after_idle_timeout() -> io::Result<()> {
    use std::fs;
    use substate_client::IDLE_TIMEOUT;

    let root = tempfile::tempdir()?;
    let dir = root.path().join("idle");
    let home = Home::open(dir.clone())?;
    let path = home.checkpoint(true);
    let scenario = Scenario::login();
    let mut before = State::load(&path, Some(&scenario), Duration::ZERO)?;
    let id = &scenario.sessions[0];
    let session = before.register(id);
    session.cursor = 3;
    session.waiting = true;
    session.seen = Some(Duration::ZERO);
    before.step = 3;
    before.save(&path)?;

    // The restart happens well after grace. Advance time to idle expiry
    // without sleeping. No socket from the previous process is still live.
    let restart = Duration::from_secs(3600);
    let restored = State::load(&path, Some(&scenario), restart)?;
    assert!(!restored.sessions[id].waiting);
    assert_eq!(restored.until_exit(restart), Some(IDLE_TIMEOUT));
    let mut time = restart;
    serve(
        home,
        || {
            let now = time;
            time = restart + IDLE_TIMEOUT;
            now
        },
        Some(&scenario),
        Mode::Fixture,
        |state| FakeService::recover(&scenario, state.step),
    )?;
    assert!(!dir.join("daemon.sock").exists());
    let after = State::load(&path, Some(&scenario), time)?;
    assert!(!after.sessions[id].active(time));
    assert_eq!(after.sessions[id].cursor, 3);
    fs::remove_dir_all(dir)
}

#[cfg(test)]
mod tests;
