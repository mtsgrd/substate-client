//! Exercise the Unix socket, daemon and actual linked worktrees together.
//! Only the authenticated service is substituted here.
use super::*;
use crate::exchange;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use substate_protocol::github::{Kind, Notice, Operation, Record, Status};
use substate_protocol::{Advice, Registration, Signal, WorkingSet, diagnostics::Diagnostic, keys};

#[path = "../../../../tests/fixtures/worktrees.rs"]
mod worktrees;
use worktrees::{FILE, ORIGINAL, Repo};

#[derive(Clone)]
struct TestService {
    operations: Arc<Mutex<Vec<(SessionId, Operation)>>>,
    key_calls: Arc<Mutex<Vec<(SessionId, keys::Operation)>>>,
    record: Arc<Mutex<Option<keys::Record>>>,
    no_app: Arc<AtomicBool>,
    offline: Arc<AtomicBool>,
    reject_wait: bool,
    waits: Arc<AtomicUsize>,
    reads: Option<mpsc::Sender<u64>>,
    opened: Option<mpsc::Sender<()>>,
    streams: Arc<Mutex<Vec<Vec<SessionId>>>>,
    sender: Arc<Mutex<Option<UnixStream>>>,
    reports: mpsc::Sender<(SessionId, WorkingSet)>,
    pending: Arc<Mutex<Option<(SessionId, Batch)>>>,
}

impl TestService {
    fn publish(&self, id: &SessionId, position: u64) {
        *self.pending.lock().unwrap() = Some((
            id.clone(),
            Batch {
                routes: vec![],
                position,
                keys: vec![keys::Notice {
                    position,
                    kind: keys::Kind::Changed,
                    key: "test/stream".into(),
                    status: "updated".into(),
                }],
                signals: vec![],
                notices: vec![],
            },
        ));
    }

    fn expire(&self) {
        use substate_client::remote::EventStream;
        self.sender
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .write_all(&[EventStream::RESCAN])
            .unwrap();
    }

    fn invalidate(&self) {
        self.sender
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .write_all(&[1, 1, 1])
            .unwrap();
    }

    fn new() -> (Self, mpsc::Receiver<(SessionId, WorkingSet)>) {
        let (reports, rx) = mpsc::channel();
        (
            Self {
                operations: Arc::default(),
                key_calls: Arc::default(),
                record: Arc::default(),
                no_app: Arc::default(),
                offline: Arc::default(),
                reject_wait: false,
                waits: Arc::default(),
                reads: None,
                opened: None,
                sender: Arc::default(),
                streams: Arc::default(),
                pending: Arc::default(),
                reports,
            },
            rx,
        )
    }
}

impl Connection for TestService {
    fn subscribe(
        &self,
        members: Vec<SessionId>,
        sink: UnixStream,
    ) -> io::Result<Option<substate_client::remote::EventStream>> {
        // A concurrent Git child may retain its inherited socket until exec.
        // Set the timeout before disconnect and wait for EOF in the test.
        sink.set_read_timeout(Some(REQUEST_TIMEOUT))?;
        self.streams.lock().unwrap().push(members);
        *self.sender.lock().unwrap() = Some(sink);
        if let Some(opened) = &self.opened {
            opened.send(()).unwrap();
        }
        Ok(None)
    }

    fn pairing_denied(&self) -> bool {
        self.reject_wait && self.waits.load(Ordering::Relaxed) != 0
    }
}

impl Service for TestService {
    fn keys(
        &mut self,
        actor: &Registration,
        op: keys::Operation,
    ) -> Result<Vec<keys::Record>, &'static str> {
        op.validate()?;
        self.key_calls
            .lock()
            .unwrap()
            .push((actor.session.clone(), op.clone()));
        match op {
            keys::Operation::End | keys::Operation::Renew | keys::Operation::Subscribe { .. } => {
                Ok(vec![])
            }
            keys::Operation::Set {
                if_version: Some(42),
                ..
            } => Err("version conflict"),
            keys::Operation::Take { .. } if self.record.lock().unwrap().is_none() => {
                Err(substate_client::remote::UNKNOWN_RESOURCE)
            }
            _ => Ok(self.record.lock().unwrap().clone().into_iter().collect()),
        }
    }

    fn repository(
        &mut self,
        actor: &Registration,
        operation: Operation,
    ) -> Result<Vec<Record>, &'static str> {
        if self.no_app.load(Ordering::Relaxed) {
            return Err("machine access denied");
        }
        self.operations
            .lock()
            .unwrap()
            .push((actor.session.clone(), operation.clone()));
        let mut record = Record {
            key: "branch/main/health".into(),
            head: "abcdef123".into(),
            status: Status::Red,
            holder: None,
            position: 100,
        };
        match operation {
            Operation::State { key: Some(key) } if key == "branch/missing" => return Ok(vec![]),
            Operation::State { key: Some(key) } => record.key = key,
            Operation::Take { .. } => record.holder = Some(actor.session.clone()),
            Operation::Release { key } if key == "branch/denied" => {
                return Err("not the fix owner");
            }
            Operation::State { key: None } | Operation::Release { .. } => {}
        }
        Ok(vec![record])
    }

    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str> {
        work.validate()?;
        self.reports.send((actor.session.clone(), work)).unwrap();
        Ok(1)
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        self.waits.fetch_add(1, Ordering::Relaxed);
        if let Some(reads) = &self.reads {
            reads.send(after).unwrap();
        }
        if self.pairing_denied() {
            return Err(PAIRING_DENIED);
        }
        if self.offline.load(Ordering::Relaxed) {
            return Err("test service disconnected");
        }
        Ok(self
            .pending
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(id, batch)| *id == actor.session && batch.position > after)
            .map(|(_, batch)| batch.clone()))
    }
}

struct Server<'a> {
    home: &'a Home,
    thread: Option<thread::JoinHandle<io::Result<()>>>,
}

impl<'a> Server<'a> {
    fn start(dir: &Path, home: &'a Home, service: impl Connection + Send + 'static) -> Self {
        let local = Home::open(dir.to_owned()).unwrap();
        let local = if home.is_embedded() {
            local.embedded()
        } else {
            local
        };
        let (ready, bound) = mpsc::channel();
        let thread = thread::spawn(move || {
            serve(local, session_clock()?, None, Mode::ZircAssisted, |_| {
                ready.send(()).unwrap();
                Ok(service)
            })
        });
        if let Err(error) = bound.recv_timeout(Duration::from_secs(5)) {
            if error == mpsc::RecvTimeoutError::Disconnected {
                thread.join().unwrap().unwrap();
            }
            panic!("daemon startup failed: {error}");
        }
        Self {
            home,
            thread: Some(thread),
        }
    }

    fn send(&self, command: Request) -> io::Result<String> {
        let stream = self
            .home
            .client(false)?
            .ok_or_else(|| io::Error::other("daemon stopped"))?;
        stream.set_read_timeout(Some(Duration::from_secs(8)))?;
        let mut output = vec![];
        exchange(stream, command, &mut output)?;
        Ok(String::from_utf8(output).unwrap())
    }

    fn session(&self, action: Action, name: &str, dir: &Path) -> io::Result<String> {
        self.send(Request::Session {
            guard: None,
            action,
            id: SessionId(name.to_owned()),
            dir: dir.to_owned(),
            fixture: false,
        })
    }
}

impl Drop for Server<'_> {
    fn drop(&mut self) {
        let _ = self.send(Request::Stop);
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

fn exercise_overlap(
    server: &Server,
    service: &TestService,
    repo: &Repo,
    name: &str,
    actor: &SessionId,
    work: &WorkingSet,
    next: &impl Fn() -> (SessionId, WorkingSet),
) {
    let signal = Signal {
        position: 2,
        report: work.report.clone(),
        path: FILE.into(),
        lines: Some(work.files[FILE].as_ref().unwrap()[0]),
        advice: Advice::Yield,
    };
    *service.pending.lock().unwrap() = Some((
        actor.clone(),
        Batch {
            routes: vec![],
            keys: vec![],
            notices: vec![],
            position: 2,
            signals: vec![signal],
        },
    ));
    assert_eq!(
        server.session(Action::Peek, name, &repo.main).unwrap(),
        "2\n"
    );
    server
        .send(Request::Reminder {
            id: SessionId(name.to_owned()),
            position: 2,
            event: Event::Queued,
        })
        .unwrap();
    assert!(
        server
            .session(Action::Wait, name, &repo.main)
            .unwrap()
            .contains("precedence")
    );
    fs::write(
        repo.main.join(FILE),
        ORIGINAL.replace("two", "edited again"),
    )
    .unwrap();
    assert_eq!(&next().0, actor);
    {
        let mut pending = service.pending.lock().unwrap();
        let (_, batch) = pending.as_mut().unwrap();
        batch.position = 3;
        batch.signals[0].position = 3;
    }
    assert!(
        server
            .session(Action::Read, name, &repo.main)
            .unwrap()
            .contains("precedence")
    );
    fs::write(repo.main.join(FILE), ORIGINAL.replace("five", "moved")).unwrap();
    assert_eq!(&next().0, actor);
}

fn check_diagnostics(server: &Server, name: &str, actor: &SessionId, work: &WorkingSet) {
    let diagnostics = server.send(Request::Diagnostics).unwrap();
    for private in [name, FILE, &actor.0, &work.report.0] {
        assert!(!diagnostics.contains(private));
    }
    let events: Vec<Diagnostic> = diagnostics
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events.iter().all(|d| d.mode == Mode::ZircAssisted));
    assert!(
        events
            .iter()
            .any(|d| d.event == Event::Queued && d.position == 2)
    );
    assert!(
        events
            .iter()
            .any(|d| d.event == Event::EditedAgain && d.position == 2)
    );
    assert!(
        events
            .iter()
            .any(|d| d.event == Event::Moved && d.position == 3)
    );
}

fn check_restart(
    location: &Path,
    home: &Home,
    service: &TestService,
    repo: &Repo,
    name: &str,
    actor: SessionId,
    next: &impl Fn() -> (SessionId, WorkingSet),
) {
    fs::write(repo.main.join(FILE), ORIGINAL.replace("seven", "offline")).unwrap();
    let server = Server::start(location, home, service.clone());
    let (id, latest) = next();
    assert_eq!(id, actor);
    assert_eq!(latest.files[FILE].as_ref().unwrap()[0].start.get(), 7);
    assert_eq!(server.session(Action::Read, name, &repo.main).unwrap(), "");
    service.offline.store(true, Ordering::Relaxed);
    assert!(server.session(Action::Read, name, &repo.main).is_err());
    service.offline.store(false, Ordering::Relaxed);
    let (id, rescan) = next();
    assert_eq!(id, actor);
    assert_eq!(rescan.files, latest.files);
    assert_ne!(rescan.report, latest.report);
    let diagnostics = server.send(Request::Diagnostics).unwrap();
    let events: Vec<_> = diagnostics
        .lines()
        .map(|line| serde_json::from_str::<Diagnostic>(line).unwrap().event)
        .collect();
    for event in [Event::Disconnected, Event::Reconnected, Event::Rescan] {
        assert!(events.contains(&event), "missing {event:?}");
    }
    server.session(Action::End, name, &repo.main).unwrap();
    assert!(
        service
            .key_calls
            .lock()
            .unwrap()
            .contains(&(actor.clone(), keys::Operation::End))
    );
    server.session(Action::Start, name, &repo.main).unwrap();
    assert_ne!(next().0, actor);
}

#[test]
fn late_codex_requests_cannot_reopen_or_rebind_a_finished_session() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service);
    let name = "reused";
    server.session(Action::Start, name, &repo.main).unwrap();
    let (original, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    let late = |action| {
        server
            .send(Request::Session {
                id: SessionId(name.into()),
                dir: repo.main.clone(),
                fixture: false,
                guard: Some(original.clone()),
                action,
            })
            .unwrap()
    };
    server.session(Action::End, name, &repo.main).unwrap();
    assert!(late(Action::Read).is_empty());
    assert!(late(Action::Peek).is_empty());
    assert!(
        server
            .send(Request::Status)
            .unwrap()
            .contains("active=0 waits=0")
    );
    server.session(Action::Start, name, &repo.linked).unwrap();
    assert!(late(Action::Read).is_empty());
    assert!(late(Action::Peek).is_empty());
    assert!(
        server
            .send(Request::Status)
            .unwrap()
            .contains("active=1 waits=0")
    );
}

#[test]
fn losing_the_print_confirmation_does_not_repeat_a_listener() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let repo = Repo::new();
    let (service, _reports) = TestService::new();
    let server = Server::start(home.path(), &home, service);
    server.session(Action::Start, "login", &repo.main).unwrap();
    let request = Request::Session {
        id: SessionId("login".into()),
        dir: repo.main.clone(),
        action: Action::Wait,
        fixture: false,
        guard: None,
    };
    // Drop the reply socket just after Printed, with the original
    // registration still available for an accidental second subscription.
    let (stream, peer) = UnixStream::pair().unwrap();
    let mut replies = crate::listener::Replies::open(stream, request, Some(&home)).unwrap();
    send(&peer, &Reply::Wake("ready".into())).unwrap();
    assert!(matches!(replies.next().unwrap(), Some(Reply::Wake(_))));
    replies.printed().unwrap();
    drop(peer);
    assert!(replies.next().is_err());
    assert!(server.send(Request::Status).unwrap().contains("waits=0"));
}

#[test]
fn a_disconnected_terminal_cannot_follow_a_reused_name() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let repo = Repo::new();
    let (mut service, _reports) = TestService::new();
    let (reads, cursors) = mpsc::channel();
    service.reads = Some(reads);
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "login", &repo.main).unwrap();
    let request = Request::Session {
        id: SessionId("login".into()),
        dir: repo.main.clone(),
        action: Action::Wait,
        fixture: false,
        guard: None,
    };
    let stream = home.client(false).unwrap().unwrap();
    let mut replies = crate::listener::Replies::open(stream, request, Some(&home)).unwrap();
    cursors.recv_timeout(REQUEST_TIMEOUT).unwrap();
    drop(server);

    // Let retirement and reuse win the race with the old listener's next read.
    let next = Server::start(home.path(), &home, service);
    next.session(Action::End, "login", &repo.main).unwrap();
    next.session(Action::Start, "login", &repo.main).unwrap();
    assert!(replies.next().is_err());
    assert!(
        next.send(Request::Status)
            .unwrap()
            .contains("active=1 waits=0")
    );
}

#[test]
fn live_registration_tracks_edits_recovers_cursors_and_clears_work() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, rx) = TestService::new();
    let next = || {
        rx.recv_timeout(Duration::from_secs(8))
            .expect("expected report")
    };
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    let name = "private-session-name";
    assert!(server.session(Action::Read, name, &repo.main).is_err());
    server
        .session(Action::Start, name, &repo.main.join("src"))
        .unwrap();
    let (actor, initial) = next();
    assert_eq!(initial.base, repo.base);
    assert_ne!(actor.0, name);
    assert!(server.session(Action::Read, name, &repo.linked).is_err());
    assert!(
        server
            .session(Action::Start, "other", &Repo::new().main)
            .is_err()
    );

    server
        .session(Action::Start, "linked", &repo.linked)
        .unwrap();
    let (linked, _) = next();
    assert_ne!(actor, linked);
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "edited")).unwrap();
    let (id, work) = next();
    assert_eq!(id, actor);
    exercise_overlap(&server, &service, &repo, name, &actor, &work, &next);
    check_diagnostics(&server, name, &actor, &work);
    server.session(Action::End, "linked", &repo.linked).unwrap();
    assert!(
        service
            .key_calls
            .lock()
            .unwrap()
            .contains(&(linked, keys::Operation::End))
    );
    assert!(rx.try_recv().is_err());
    drop(server);

    check_restart(&location, &home, &service, &repo, name, actor, &next);
}

#[test]
fn idle_sessions_have_only_the_away_deadline_and_make_no_background_calls() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let (mut service, rx) = TestService::new();
    let mut live = Live::default();
    let mut state = State::load(&dir.path().join("live.json"), None, Duration::ZERO).unwrap();
    let mut trace = Trace::new(Mode::SubstateOnly, Duration::ZERO);
    let id = SessionId("agent".into());
    live.register(&mut state, &Action::Start, &id, &repo.main)
        .unwrap();
    state.register(&id).seen = Some(Duration::ZERO);
    {
        let observer = live.observers().next().unwrap();
        let mut fds = [PollFd::new(observer, PollFlags::IN)];
        let timeout = Timespec::try_from(Duration::from_secs(5)).unwrap();
        assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
    }
    live.tick(&mut state, &mut service, &mut trace, Duration::ZERO);
    rx.try_recv().expect("initial report");
    let binding = state
        .sessions
        .get_mut(&id)
        .unwrap()
        .binding
        .as_mut()
        .unwrap();
    binding.track(&lease(vec![binding.actor.session.clone()], vec![]));
    let grace_end = state.sessions[&id].away_at().unwrap();
    assert_eq!(live.deadline(&state, Duration::ZERO), Some(grace_end));
    for now in [grace_end / 2, grace_end, grace_end * 2] {
        live.tick(&mut state, &mut service, &mut trace, now);
    }
    assert!(service.key_calls.lock().unwrap().is_empty());
    assert_eq!(service.waits.load(Ordering::Relaxed), 0);
    assert!(rx.try_recv().is_err());
    assert_eq!(live.observers().count(), 0);
    assert_eq!(
        state.until_exit(grace_end),
        Some(substate_client::IDLE_TIMEOUT)
    );
}

#[test]
fn repository_commands_use_the_registered_actor_and_leave_the_cursor_alone() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    let name = "local-name";
    let run = |words: &[&str]| server.session(Action::parse(words)?, name, &repo.main);
    assert!(run(&["state"]).is_err());
    run(&["start"]).unwrap();
    let (id, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(run(&["state"]).unwrap().contains("branch/main/health"));
    for key in ["branch/main/head", "branch/main/health", "push/abcdef123"] {
        assert!(run(&["state", key]).unwrap().contains(key));
    }
    assert!(run(&["state", "branch/missing"]).unwrap().is_empty());
    let key = "branch/main/health";
    let claimed = run(&["take", key]).unwrap();
    assert!(claimed.contains("red") && claimed.contains("You own the fix"));
    assert!(!claimed.contains(&id.0));
    assert!(
        run(&["release", key])
            .unwrap()
            .contains("No one owns the fix")
    );
    assert_eq!(
        run(&["release", "branch/denied"]).unwrap_err().to_string(),
        "not the fix owner"
    );
    assert!(
        server
            .session(Action::parse(&["take", key]).unwrap(), name, &repo.linked)
            .is_err()
    );
    let requests = service.operations.lock().unwrap();
    assert_eq!(requests.len(), 8);
    assert!(requests.iter().all(|(actor, _)| actor == &id));
    assert_eq!(requests[0].1, Operation::State { key: None });
    assert_eq!(requests[5].1, Operation::Take { key: key.into() });
    assert_eq!(requests[6].1, Operation::Release { key: key.into() });
    assert_eq!(service.waits.load(Ordering::Relaxed), 0);
    let state = State::load(&home.checkpoint(false), None, session_clock().unwrap()()).unwrap();
    assert_eq!(state.sessions[&SessionId(name.into())].cursor, 0);
}

#[test]
fn repository_notices_use_the_same_peek_print_and_acknowledgment_as_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(&location, &home, service.clone());
    let repo = Repo::new();
    let name = "private-session";
    let run = |action| server.session(action, name, &repo.main).unwrap();
    run(Action::Start);
    let (actor, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    let note = Notice {
        position: 2,
        kind: Kind::Passed,
        wake: false,
        head: "fedcba98765".into(),
        branch: "private-branch".into(),
        path: None,
        lines: None,
    };
    let mut batch = Batch {
        routes: vec![],
        keys: vec![],
        position: 2,
        signals: vec![],
        notices: vec![note.clone()],
    };
    *service.pending.lock().unwrap() = Some((actor.clone(), batch.clone()));
    assert_eq!(run(Action::Read), "");
    batch.position = 5;
    batch.notices.push(Notice {
        position: 3,
        kind: Kind::Landed,
        wake: true,
        path: Some(FILE.into()),
        ..note
    });
    *service.pending.lock().unwrap() = Some((actor, batch));
    for _ in 0..2 {
        assert_eq!(run(Action::Peek), "5\n");
    }
    let id = SessionId(name.into());
    server
        .send(Request::Reminder {
            id: id.clone(),
            position: 5,
            event: Event::Queued,
        })
        .unwrap();

    refuse_other_events(&server, &id);
    let read = Request::Session {
        guard: None,
        fixture: false,
        action: Action::Read,
        id,
        dir: repo.main.clone(),
    };
    let stream = home.client(false).unwrap().unwrap();
    assert_eq!(
        exchange(stream, read, &mut [][..]).unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    let events = || {
        let data = server.send(Request::Diagnostics).unwrap();
        for private in [name, FILE, "private-branch", "fedcba9"] {
            assert!(!data.contains(private));
        }
        data.lines()
            .map(|line| {
                let d: Diagnostic = serde_json::from_str(line).unwrap();
                (d.event, d.position)
            })
            .collect::<Vec<_>>()
    };
    assert!(
        !events()
            .iter()
            .any(|(e, _)| matches!(e, Event::Printed | Event::Acknowledged))
    );
    let output = run(Action::Wait);
    assert!(output.starts_with("Replaying an unconfirmed wake.\n"));
    assert!(output.contains("fedcba9 landed on private-branch"));
    assert!(output.contains(FILE));
    assert!(output.lines().last().unwrap().contains("Checks passed"));
    assert_eq!(run(Action::Read), "");
    let log = events();
    for row in [
        (Event::Expected, 5),
        (Event::Queued, 5),
        (Event::Received, 5),
        (Event::Replay, 5),
        (Event::Printed, 3),
        (Event::Note, 2),
        (Event::Printed, 2),
        (Event::OutputFailed, 5),
        (Event::ReadWait, 5),
        (Event::Acknowledged, 5),
    ] {
        assert_eq!(log.iter().filter(|&&e| e == row).count(), 1, "{row:?}");
    }
}

fn lease(holders: Vec<SessionId>, queue: Vec<SessionId>) -> keys::Record {
    keys::Record {
        key: "lease/sim".into(),
        value: None,
        resource_created: true,
        status: "held".into(),
        commit: None,
        holders,
        queue,
        slots: 1,
        term: 4,
        version: 2,
        position: 9,
        link: None,
        detail: None,
        paths: vec![],
        source: keys::Source {
            kind: keys::Writer::Service,
            id: "service".into(),
            at: 123,
        },
    }
}

fn wait_for_call(service: &TestService, matches: impl Fn(&keys::Operation) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !service
        .key_calls
        .lock()
        .unwrap()
        .iter()
        .any(|(_, op)| matches(op))
    {
        assert!(Instant::now() < deadline, "missing key operation");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn missing_resources_require_explicit_creation_and_creation_never_takes_a_slot() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, service.clone());
    let run = |words: &[&str]| server.session(Action::parse(words)?, "one", &repo.main);
    run(&["start"]).unwrap();
    let (actor, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    for words in [&["take", "sim"][..], &["take", "sim", "--wait"]] {
        let error = run(words).unwrap_err().to_string();
        assert!(error.contains("substate create-resource sim --session NAME"));
    }
    // A legacy lease must not be accepted as a grant or tracked for renewal.
    *service.record.lock().unwrap() = Some(keys::Record {
        resource_created: false,
        ..lease(vec![actor.clone()], vec![])
    });
    let legacy = run(&["take", "sim"]).unwrap_err();
    assert!(legacy.to_string().contains("create-resource sim"));
    let detail = "iOS devices";
    *service.record.lock().unwrap() = Some(keys::Record {
        status: "free".into(),
        slots: 2,
        detail: Some(detail.into()),
        ..lease(vec![], vec![])
    });
    let created = run(&["create-resource", "sim", "--slots", "2", "--detail", detail]).unwrap();
    assert!(created.contains("holders=0/2") && created.contains(detail));
    let calls = service.key_calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|(id, _)| id == &actor));
    assert!(matches!(&calls[3].1,
        keys::Operation::CreateResource { key, slots: Some(2), detail: Some(text) }
        if key == "sim" && text == detail));
    drop(calls);
    *service.record.lock().unwrap() = Some(lease(vec![actor], vec![]));
    assert!(run(&["take", "sim"]).unwrap().contains("You hold a slot"));
}

#[test]
fn queued_take_does_not_consume_wakes_or_renew_a_different_holder() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    let run = |words: &[&str], name: &str| {
        let path = if name == "one" {
            &repo.main
        } else {
            &repo.linked
        };
        server.session(Action::parse(words)?, name, path)
    };
    run(&["start"], "one").unwrap();
    let (first, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    run(&["start"], "two").unwrap();
    let (second, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    *service.record.lock().unwrap() = Some(lease(vec![first.clone()], vec![]));
    assert!(
        run(&["take", "sim", "--term", "4"], "one")
            .unwrap()
            .contains("You hold")
    );
    assert!(run(&["take", "sim"], "two").is_err());
    *service.record.lock().unwrap() = Some(lease(vec![first.clone()], vec![second.clone()]));
    thread::scope(|scope| {
        let waiter = scope.spawn(|| run(&["take", "sim", "--wait"], "two"));
        wait_for_call(&service, |op| {
            matches!(op, keys::Operation::Take { wait: true, .. })
        });
        let status = run(&["state", "lease/sim"], "two").unwrap();
        assert!(
            status.contains("holders=1/1")
                && status.contains("queued=1")
                && !status.contains(&first.0)
                && !status.contains(&second.0)
        );
        assert!(run(&["read"], "two").unwrap().is_empty());
        assert!(!waiter.is_finished());
        *service.record.lock().unwrap() = Some(lease(vec![second.clone()], vec![]));
        service.invalidate();
        assert!(waiter.join().unwrap().unwrap().contains("You hold"));
    });
    verify_renewals(&service, &first, &second);
    run(&["end"], "two").unwrap();
    assert!(
        service
            .key_calls
            .lock()
            .unwrap()
            .contains(&(second, keys::Operation::End))
    );
}

const DEPLOY_COMMIT: &str = "2170fde123456789012345678901234567890abc";

fn seed_deployment(service: &TestService, key: &str) {
    *service.record.lock().unwrap() = Some(keys::Record {
        key: key.into(),
        resource_created: false,
        status: "ready".into(),
        commit: Some(DEPLOY_COMMIT.into()),
        paths: vec![FILE.into()],
        detail: Some("deployed".into()),
        link: Some("https://example.test".into()),
        ..lease(vec![], vec![])
    });
}

#[test]
fn keyed_wait_subscribes_once_and_uses_the_regular_delivery_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    let run = |words: &[&str]| server.session(Action::parse(words)?, "watcher", &repo.main);
    run(&["start"]).unwrap();
    let (actor, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    let key = "deploy/web";
    seed_deployment(&service, key);
    verify_custom_listing(&service, key, &run);
    thread::scope(|scope| {
        let waiter = scope.spawn(|| run(&["watch", key, "test/build"]));
        wait_for_call(&service, |op| {
            matches!(op, keys::Operation::Subscribe { .. })
        });
        *service.pending.lock().unwrap() = Some((
            actor.clone(),
            Batch {
                routes: vec![],
                keys: vec![keys::Notice {
                    position: 8,
                    kind: keys::Kind::Changed,
                    key: key.into(),
                    status: "ready".into(),
                }],
                signals: vec![],
                notices: vec![],
                position: 10,
            },
        ));
        service.invalidate();
        let output = waiter.join().unwrap().unwrap();
        assert!(output.contains(key) && output.contains("ready"));
    });
    assert!(run(&["read"]).unwrap().is_empty());
    let calls = service.key_calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(_, op)| matches!(op, keys::Operation::Subscribe { .. }))
            .count(),
        1
    );
    assert!(calls.contains(&(
        actor,
        keys::Operation::Subscribe {
            keys: vec![key.into(), "test/build".into()]
        }
    )));
    verify_key_diagnostics(&server, key);
}

#[test]
fn an_unresponsive_waiter_cannot_renew_and_disconnect_cancels_the_queue() {
    use std::io::{BufRead, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    server.session(Action::Start, "agent", &repo.main).unwrap();
    let (actor, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    *service.record.lock().unwrap() =
        Some(lease(vec![SessionId("other".into())], vec![actor.clone()]));
    let stream = home.client(false).unwrap().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    send(
        &stream,
        &Request::Session {
            guard: None,
            fixture: false,
            dir: repo.main.clone(),
            id: SessionId("agent".into()),
            action: Action::parse(&["take", "sim", "--wait"]).unwrap(),
        },
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    assert!(matches!(
        serde_json::from_str::<Reply>(&line).unwrap(),
        Reply::CheckActivity
    ));
    assert!(server.send(Request::Status).unwrap().contains("waits=1"));
    assert!(
        !service
            .key_calls
            .lock()
            .unwrap()
            .contains(&(actor.clone(), keys::Operation::Renew))
    );
    send(&stream, &Request::Active).unwrap();
    wait_for_call(&service, |op| matches!(op, keys::Operation::Renew));
    drop(stream);
    wait_for_call(
        &service,
        |op| matches!(op,keys::Operation::Release{key} if key=="sim"),
    );
    assert!(server.send(Request::Status).unwrap().contains("waits=0"));
    verify_cancelled_request(&server);
}

fn verify_cancelled_request(server: &Server<'_>) {
    let rows: Vec<Diagnostic> = server
        .send(Request::Diagnostics)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|d: &Diagnostic| matches!(d.event, Event::LeaseQueued | Event::LeaseCancelled))
        .collect();
    assert_eq!(
        rows.iter().map(|d| d.event).collect::<Vec<_>>(),
        [Event::LeaseQueued, Event::LeaseCancelled]
    );
    assert!(rows[0].correlation > Diagnostic::HANDLES);
    assert_eq!(rows[0].correlation, rows[1].correlation);
}

fn verify_custom_listing(
    service: &TestService,
    key: &str,
    run: &impl Fn(&[&str]) -> io::Result<String>,
) {
    let status = run(&["state"]).unwrap();
    assert!(status.contains(key) && status.contains("branch/main/health"));
    assert!(status.contains("ready at 2170fde") && !status.contains(DEPLOY_COMMIT));
    assert!(status.contains("source=GitHub"));
    service.no_app.store(true, Ordering::Relaxed);
    assert!(run(&["state", "branch/main/health"]).is_err());
    assert!(run(&["state"]).unwrap().contains("version=2"));
    let detail = run(&["state", key]).unwrap();
    assert!(detail.contains(&format!("commit={DEPLOY_COMMIT}")) && !detail.contains("GitHub"));
    assert_eq!(
        run(&["set", key, "ready", "--if-version", "42"])
            .unwrap_err()
            .to_string(),
        "version conflict"
    );
    let line = run(&[
        "set",
        key,
        "ready",
        "--if-version",
        "1",
        "--commit",
        DEPLOY_COMMIT,
        "--paths",
        FILE,
    ])
    .unwrap();
    assert!(matches!(
        service.key_calls.lock().unwrap().last(),
        Some((_, keys::Operation::Set { commit: Some(id), if_version: Some(1), paths, .. }))
            if id == DEPLOY_COMMIT && paths == &[FILE]
    ));
    assert!(
        line.contains("detail=deployed")
            && line.contains(FILE)
            && line.contains("https://example.test")
    );
}

fn verify_key_diagnostics(server: &Server<'_>, key: &str) {
    let diagnostics = server.send(Request::Diagnostics).unwrap();
    assert!(!diagnostics.contains(key) && !diagnostics.contains(DEPLOY_COMMIT));
    let events: Vec<Diagnostic> = diagnostics
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        events
            .iter()
            .any(|e| e.event == Event::Printed && e.position == 8)
    );
    assert!(
        events
            .iter()
            .any(|e| e.event == Event::Acknowledged && e.position == 10)
    );
}

fn verify_renewals(service: &TestService, first: &SessionId, second: &SessionId) {
    let calls = service.key_calls.lock().unwrap().clone();
    assert_eq!(
        calls
            .iter()
            .filter(|(_, op)| matches!(op, keys::Operation::Take { wait: true, .. }))
            .count(),
        1
    );
    assert!(!calls.contains(&(first.clone(), keys::Operation::Renew)));
    assert!(calls.contains(&(second.clone(), keys::Operation::Renew)));
}

fn refuse_other_events(server: &Server<'_>, id: &SessionId) {
    // An adapter can only describe its own reminder.
    let forged = Request::Reminder {
        id: id.clone(),
        position: 5,
        event: Event::Acknowledged,
    };
    assert!(server.send(forged).is_err());
}

#[test]
fn public_lookup_only_reads_the_existing_worktree_registration() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    let name = "private";
    let lookup = |dir: &Path| {
        server.send(Request::PublicRegistration {
            id: SessionId(name.into()),
            checkout: substate_observation::discover(dir).unwrap(),
        })
    };
    assert!(lookup(&repo.main).is_err());
    server.session(Action::Start, name, &repo.main).unwrap();
    let (actor, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    // Start replies before the daemon finishes saving its last-seen time.
    // Wait for that turn to finish before comparing the whole checkpoint.
    server.send(Request::Status).unwrap();
    let checkpoint = || fs::read(home.checkpoint(false)).unwrap();
    let before = checkpoint();
    let calls = service.waits.load(Ordering::Relaxed);
    assert_eq!(lookup(&repo.main.join("src")).unwrap(), actor.0);
    assert!(lookup(&repo.linked).is_err());
    assert!(checkpoint() == before);
    assert_eq!(service.waits.load(Ordering::Relaxed), calls);
    assert!(service.key_calls.lock().unwrap().is_empty());
    server.session(Action::End, name, &repo.main).unwrap();
    assert!(lookup(&repo.main).is_err());
    server.session(Action::Start, name, &repo.main).unwrap();
    assert_ne!(lookup(&repo.main).unwrap(), actor.0);
}

#[test]
fn pairing_limits_first_start_and_recovery_to_the_same_git_common_directory() {
    let repo = Repo::new();
    let other = Repo::new();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("live.json");
    let repository = |root| substate_observation::discover(root).unwrap().1;
    let paired = repository(&repo.main);
    let mut state = State::load(&path, None, Duration::ZERO).unwrap();
    state.bind_repository(Some(&paired)).unwrap();
    let mut live = Live::default();
    let id = SessionId("linked".into());
    let register = |live: &mut Live, state: &mut State, action, root: &Path| {
        live.register(state, &action, &id, root)
    };
    assert!(register(&mut live, &mut state, Action::Read, &repo.main).is_err());
    assert!(register(&mut live, &mut state, Action::Start, &other.main).is_err());
    assert!(state.sessions.is_empty());
    register(&mut live, &mut state, Action::Start, &repo.linked).unwrap();
    assert_eq!(state.scope.as_ref().unwrap().repository, paired);
    state.save(&path).unwrap();
    let mut recovered = State::load(&path, None, Duration::ZERO).unwrap();
    assert!(
        recovered
            .bind_repository(Some(&repository(&other.main)))
            .is_err()
    );
    recovered.bind_repository(Some(&paired)).unwrap();
    register(&mut live, &mut recovered, Action::Read, &repo.linked).unwrap();
}

#[test]
fn rejected_pairing_ends_waits_and_does_not_resume_observation_on_restart() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (mut service, _reports) = TestService::new();
    service.reject_wait = true;
    let server = Server::start(home.path(), &home, service.clone());
    server
        .session(Action::Start, "primary", &repo.main)
        .unwrap();
    server
        .session(Action::Start, "linked", &repo.linked)
        .unwrap();
    let error = server
        .session(Action::Wait, "primary", &repo.main)
        .unwrap_err();
    assert_eq!(error.to_string(), PAIRING_DENIED);
    drop(server);
    assert_eq!(service.waits.load(Ordering::Relaxed), 1);
    assert!(home.connect().unwrap().is_none());
    let (fresh, _reports) = TestService::new();
    let server = Server::start(home.path(), &home, fresh);
    assert!(
        server
            .send(Request::Status)
            .unwrap()
            .contains("active=0 waits=0")
    );
}

#[test]
fn one_stream_follows_all_published_ids_and_ignores_ipc_activity() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (a, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    server.session(Action::Start, "b", &repo.linked).unwrap();
    let (b, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    server.session(Action::Start, "a", &repo.main).unwrap();
    server.session(Action::End, "a", &repo.main).unwrap();
    server.session(Action::End, "b", &repo.linked).unwrap();
    server.send(Request::Status).unwrap();
    assert_eq!(
        *service.streams.lock().unwrap(),
        [vec![a.clone()], vec![a, b.clone()], vec![b]]
    );
    let mut socket = service.sender.lock().unwrap().take().unwrap();
    assert_eq!(socket.read(&mut [0]).unwrap(), 0);
    assert_eq!(service.waits.load(Ordering::Relaxed), 0);
}

#[test]
fn a_reconnected_wait_reads_from_its_confirmed_position_on_ready() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (mut service, reports) = TestService::new();
    let (reads, cursors) = mpsc::channel();
    let (opened, connected) = mpsc::channel();
    service.reads = Some(reads);
    service.opened = Some(opened);
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (id, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    service.publish(&id, 4);
    server.session(Action::Read, "a", &repo.main).unwrap();
    assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
    thread::scope(|scope| {
        let waiter = scope.spawn(|| server.session(Action::Wait, "a", &repo.main));
        assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 4);
        service.invalidate();
        assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 4);
        service.sender.lock().unwrap().take();
        connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
        server.send(Request::Status).unwrap();
        assert!(cursors.try_recv().is_err());
        service.publish(&id, 9);
        service.invalidate();
        assert!(waiter.join().unwrap().unwrap().contains("test/stream"));
        assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 4);
    });
    service.invalidate();
    assert!(
        server
            .session(Action::Read, "a", &repo.main)
            .unwrap()
            .is_empty()
    );
    assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 9);
    assert!(cursors.try_recv().is_err());
}

#[test]
fn expired_members_are_reported_with_new_ids_before_resubscribing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (mut service, reports) = TestService::new();
    let (opened, connected) = mpsc::channel();
    service.opened = Some(opened);
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (actor, before) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    service.expire();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let (same, fresh) = reports.try_recv().expect("reported before retry");
    assert_eq!(actor, same);
    assert_eq!(before.files, fresh.files);
    assert_ne!(before.report, fresh.report);
    assert_eq!(service.waits.load(Ordering::Relaxed), 0);
    assert_eq!(*service.streams.lock().unwrap(), [vec![actor], vec![same]]);
}

#[test]
fn a_blocked_key_wait_restores_its_subscription_only_after_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (mut service, reports) = TestService::new();
    let (reads, cursors) = mpsc::channel();
    let (opened, connected) = mpsc::channel();
    service.reads = Some(reads);
    service.opened = Some(opened);
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (actor, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let key = "test/independent";
    let op = keys::Operation::Subscribe {
        keys: vec![key.into(), "deploy/prod".into()],
    };
    let expected = (actor.clone(), op.clone());
    thread::scope(|scope| {
        let waiter = scope.spawn(|| server.session(Action::Keys(op), "a", &repo.main));
        assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
        service.invalidate();
        assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
        let calls = [expected.clone(), expected];
        assert_eq!(*service.key_calls.lock().unwrap(), calls[..1]);
        service.expire();
        connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
        assert_eq!(*service.key_calls.lock().unwrap(), calls);
        assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
        *service.pending.lock().unwrap() = Some((
            actor,
            Batch {
                routes: vec![],
                position: 11,
                keys: vec![keys::Notice {
                    position: 11,
                    kind: keys::Kind::Changed,
                    key: key.into(),
                    status: "updated".into(),
                }],
                signals: vec![],
                notices: vec![],
            },
        ));
        service.invalidate();
        let text = waiter.join().unwrap().unwrap();
        assert_eq!(text.matches(key).count(), 1);
        assert_eq!(*service.key_calls.lock().unwrap(), calls);
    });
}

fn repo_with_origin() -> Repo {
    let repo = Repo::new();
    worktrees::git(
        &repo.main,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/TestOrg/Example.git",
        ],
    );
    worktrees::git(
        &repo.main,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    worktrees::git(&repo.main, &["remote", "set-head", "origin", "main"]);
    repo
}

fn labelled_start(server: &Server, root: &Path, name: &str, flags: &[&str]) -> io::Result<String> {
    let (action, id) = crate::args::session(&[&["start", "--session", name][..], flags].concat())?;
    server.session(action, &id.0, root)
}

#[test]
fn failed_remote_setup_stays_local_and_retries_with_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service);
    let repo = Repo::new();
    let git = |args: &[&str]| worktrees::git(&repo.linked, args);
    let start = || {
        labelled_start(
            &server,
            &repo.linked,
            "private-session",
            &["--title", "private-title"],
        )
    };
    git(&["remote", "add", "origin", repo.main.to_str().unwrap()]);
    git(&[
        "remote",
        "add",
        "private-fork",
        "https://private-user@example.invalid/private-repo",
    ]);
    let choice = start().unwrap_err().to_string();
    assert!(choice.contains("git remote") && choice.contains("substate.remote"));
    git(&[
        "config",
        "--local",
        "--replace-all",
        "substate.remote",
        "origin",
    ]);
    let head = start().unwrap_err().to_string();
    assert!(
        head.contains("git fetch origin") && head.contains("git remote set-head origin --auto")
    );
    let log = server.send(Request::Diagnostics).unwrap();
    for text in [choice, head, log] {
        assert!(!text.contains("private-") && !text.contains(repo.main.to_str().unwrap()));
    }
    assert!(reports.try_recv().is_err());
    assert!(!home.checkpoint(false).exists());
    git(&["fetch", "origin"]);
    git(&["remote", "set-head", "origin", "--auto"]);
    start().unwrap();
    let (_, work) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    assert_eq!(work.base, repo.base);
    assert_eq!(work.task_title.as_deref(), Some("private-title"));
}

#[test]
fn local_setup_errors_distinguish_missing_commits_branches_and_shared_history() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service);
    let repo = Repo::new();
    let start = || server.session(Action::Start, "new", &repo.linked);
    let failure = || start().unwrap_err().to_string();
    worktrees::git(&repo.linked, &["switch", "--orphan", "new"]);
    assert!(failure().contains("first commit"));
    worktrees::git(&repo.linked, &["commit", "--allow-empty", "-m", "root"]);
    assert!(failure().contains("no common ancestor"));
    worktrees::git(&repo.main, &["branch", "-m", "old-main"]);
    assert!(failure().contains("git branch main BASE"));
    assert!(reports.try_recv().is_err());
    let base = worktrees::git(&repo.linked, &["rev-parse", "HEAD"]);
    worktrees::git(&repo.linked, &["branch", "main", &base]);
    start().unwrap();
    assert_eq!(reports.recv_timeout(REQUEST_TIMEOUT).unwrap().1.base, base);
}

fn stage_unsupported_path(repo: &Repo) -> &'static str {
    let name = "tracked-private\tfile";
    fs::write(repo.linked.join(name), "private contents").unwrap();
    worktrees::git(&repo.linked, &["add", name]);
    name
}

#[test]
fn rejected_first_snapshot_does_not_leave_a_reporting_session() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service);
    let repo = Repo::new();
    let name = stage_unsupported_path(&repo);
    let start = || server.session(Action::Start, "new", &repo.linked);
    let error = start().unwrap_err().to_string();
    assert!(error.contains("git status") && !error.contains("private"));
    assert!(server.send(Request::Status).unwrap().contains("active=0"));
    assert!(reports.try_recv().is_err());
    worktrees::git(&repo.linked, &["mv", name, "valid"]);
    assert!(
        server
            .session(Action::Read, "new", &repo.linked)
            .unwrap_err()
            .to_string()
            .contains("substate start")
    );
    start().unwrap();
    let (_, work) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    assert!(work.files.contains_key("valid"));
}

#[test]
fn a_broken_scan_after_restart_only_rejects_new_registrations() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, service.clone());
    server
        .session(Action::Start, "existing", &repo.linked)
        .unwrap();
    let (actor, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    drop(server);
    let name = stage_unsupported_path(&repo);
    let server = Server::start(home.path(), &home, service);
    let error = server
        .session(Action::Start, "new", &repo.linked)
        .unwrap_err();
    assert!(error.to_string().contains("git status"));
    assert!(server.send(Request::Status).unwrap().contains("active=1"));
    worktrees::git(&repo.linked, &["mv", name, "valid"]);
    let (same, work) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    assert_eq!(actor, same);
    assert!(work.files.contains_key("valid"));
}

#[test]
fn repeated_start_edits_and_clears_labels_without_changing_identity_or_files() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_origin();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service);
    let name = "never-upload-this-name";
    let start = |flags: &[&str]| labelled_start(&server, &repo.main, name, flags).unwrap();
    let next = || reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    start(&[]);
    let (actor, original) = next();
    assert!(actor.0 != name && original.task_title.is_none());
    assert_eq!(original.repository_name.as_deref(), Some("TestOrg/Example"));
    start(&["--title", "Fix login"]);
    let (same, titled) = next();
    assert_eq!(actor, same);
    assert_eq!(titled.repository_name, original.repository_name);
    assert!(titled.report != original.report && titled.files == original.files);
    start(&["--repository-name", "custom"]);
    let (_, named) = next();
    assert_eq!(named.task_title.as_deref(), Some("Fix login"));
    assert!(named.report != titled.report && named.repository_name.as_deref() == Some("custom"));
    start(&[]);
    start(&["--repository-name", "custom", "--title", "Fix login"]);
    assert!(reports.try_recv().is_err());
    start(&["--title", "", "--repository-name", ""]);
    let (_, cleared) = next();
    assert!(
        cleared.report != named.report
            && cleared.task_title.is_none()
            && cleared.repository_name.is_none()
    );
    let log = server.send(Request::Diagnostics).unwrap();
    assert!(
        ![name, "Fix login", "TestOrg", "custom"]
            .iter()
            .any(|text| log.contains(text))
    );
}

#[test]
fn labels_are_local_to_a_binding_and_survive_restart_and_new_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let repo = repo_with_origin();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service.clone());
    let next = || reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    labelled_start(
        &server,
        &repo.main,
        "first",
        &["--title", "First only", "--repository-name", ""],
    )
    .unwrap();
    let first = next();
    server.session(Action::Start, "second", &repo.main).unwrap();
    let second = next();
    assert_ne!(first.0, second.0);
    assert_eq!(second.1.repository_name.as_deref(), Some("TestOrg/Example"));
    assert!(second.1.task_title.is_none());
    drop(server);
    let _server = Server::start(home.path(), &home, service);
    let check = || {
        let received = std::collections::BTreeMap::from([next(), next()]);
        for (actor, initial) in [&first, &second] {
            let after = &received[actor];
            assert_ne!(initial.report, after.report);
            assert_eq!(initial.task_title, after.task_title);
            assert_eq!(initial.repository_name, after.repository_name);
        }
    };
    check();
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "updated")).unwrap();
    check();
}

#[test]
fn a_compatible_update_keeps_both_kinds_of_listener_pairing_and_cursor() {
    for action in [Action::Wait, Action::Codex] {
        switch_with_listener(action);
    }
}

fn switch_with_listener(action: Action) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let install = crate::update::tests::Install::new(dir.path());
    let pairing = home.path().join("paired.json");
    fs::write(&pairing, "fixture only").unwrap();
    let (mut service, reports) = TestService::new();
    let (reads, cursors) = mpsc::channel();
    let (opened, connected) = mpsc::channel();
    service.reads = Some(reads);
    service.opened = Some(opened);
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (id, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let codex = action == Action::Codex;
    let stream = home.connect().unwrap().unwrap();
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
    send(
        &stream,
        &Request::Session {
            guard: Some(id.clone()),
            fixture: false,
            action,
            id: SessionId("a".into()),
            dir: repo.main.clone(),
        },
    )
    .unwrap();
    assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
    let status = server.send(Request::Status).unwrap();
    let checkpoint = home.checkpoint(false);
    let saved = fs::read(&checkpoint).unwrap();
    install.apply(home.path()).unwrap();
    assert!(install.path.with_extension("previous").is_file());
    assert_eq!(server.send(Request::Status).unwrap(), status);
    assert_eq!(fs::read(&pairing).unwrap(), b"fixture only");
    assert_eq!(fs::read(&checkpoint).unwrap(), saved);
    service.publish(&id, 7);
    service.invalidate();
    let mut reader = std::io::BufReader::new(&stream);
    if codex {
        assert!(matches!(
            crate::read_reply(&mut reader).unwrap(),
            Reply::Advice(Some(7))
        ));
        drop(stream);
        assert!(
            server
                .session(Action::Read, "a", &repo.main)
                .unwrap()
                .contains("test/stream")
        );
    } else {
        assert!(
            matches!(crate::read_reply(&mut reader).unwrap(), Reply::Wake(text) if text.contains("test/stream"))
        );
        send(&stream, &Request::Printed).unwrap();
        assert!(matches!(
            crate::read_reply(&mut reader).unwrap(),
            Reply::Done
        ));
    }
    assert!(
        server
            .session(Action::Read, "a", &repo.main)
            .unwrap()
            .is_empty()
    );
    assert_eq!(cursors.try_iter().last(), Some(7));
}

#[test]
fn file_view_is_read_only_scoped_and_counts_each_linked_checkout_once() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    fs::write(repo.linked.join(FILE), ORIGINAL.replace("two", "edited")).unwrap();
    let server = Server::start(&location, &home, service.clone());
    server.session(Action::Start, "viewer", &repo.main).unwrap();
    let (guard, baseline) = reports.recv_timeout(Duration::from_secs(8)).unwrap();
    assert_eq!(baseline.base, repo.base);
    let lookup = |root: &Path, path: &str| {
        let stream = home.client(false).unwrap().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        send(
            &stream,
            &Request::FileView {
                id: SessionId("viewer".into()),
                checkout: substate_observation::discover(root).unwrap(),
                path: path.into(),
                guard: guard.clone(),
            },
        )
        .unwrap();
        crate::read_reply(&mut io::BufReader::new(stream)).unwrap()
    };
    for name in ["bob", "also-bob"] {
        server.session(Action::Start, name, &repo.linked).unwrap();
    }
    server.send(Request::Status).unwrap();
    let before = fs::read(home.checkpoint(false)).unwrap();
    let calls = service.waits.load(Ordering::Relaxed);
    let Reply::FileView(view) = lookup(&repo.main, FILE) else {
        panic!("expected view")
    };
    assert_eq!(view.ranges, vec![vec![[2, 2]]]);
    assert_eq!(view.unplaced, 0);
    assert!(matches!(lookup(&repo.main, "../other"), Reply::Error(_)));
    assert!(matches!(lookup(&repo.linked, FILE), Reply::Error(_)));
    assert!(fs::read(home.checkpoint(false)).unwrap() == before);
    assert_eq!(service.waits.load(Ordering::Relaxed), calls);
    server.session(Action::End, "viewer", &repo.main).unwrap();
    server.session(Action::Start, "viewer", &repo.main).unwrap();
    assert!(matches!(lookup(&repo.main, FILE), Reply::Error(_)));
}

#[test]
fn embedded_wait_wakes_when_the_first_worktree_withdraws() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let home = Home::open(dir.path().join("home"))?.embedded();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, embedded::Local::default());
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "first"))?;
    server.session(Action::Start, "a", &repo.main)?;
    fs::write(repo.linked.join(FILE), ORIGINAL.replace("two", "second"))?;
    server.session(Action::Start, "b", &repo.linked)?;
    assert!(
        server
            .session(Action::Read, "a", &repo.main)?
            .contains("Continue there")
    );
    assert!(
        server
            .session(Action::Read, "b", &repo.linked)?
            .contains("work elsewhere")
    );

    thread::scope(|scope| -> io::Result<()> {
        let waiter = scope.spawn(|| server.session(Action::Wait, "b", &repo.linked));
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        while !server.send(Request::Status)?.contains("waits=1") {
            assert!(Instant::now() < deadline, "wait did not register");
            thread::yield_now();
        }
        fs::write(repo.main.join(FILE), ORIGINAL)?;
        assert!(waiter.join().unwrap()?.contains("resume."));
        Ok(())
    })?;
    assert!(server.session(Action::Read, "b", &repo.linked)?.is_empty());
    server.session(Action::End, "a", &repo.main)?;
    server.session(Action::End, "b", &repo.linked)?;
    assert!(server.send(Request::Status)?.contains("active=0 waits=0"));
    Ok(())
}

#[test]
fn embedded_restart_ignores_saved_cursors_and_forgets_registrations() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let home = Home::open(dir.path().join("home"))?.embedded();
    let repo = Repo::new();
    let path = home.checkpoint(false);
    fs::write(&path, "unrelated checkpoint")?;
    let server = Server::start(home.path(), &home, embedded::Local::default());
    server.session(Action::Start, "a", &repo.main)?;
    assert!(server.send(Request::Status)?.contains("active=1"));
    drop(server);
    let server = Server::start(home.path(), &home, embedded::Local::default());
    assert!(server.send(Request::Status)?.contains("active=0"));
    assert!(server.session(Action::Read, "a", &repo.main).is_err());
    assert_eq!(fs::read_to_string(path)?, "unrelated checkpoint");
    Ok(())
}

#[test]
fn embedded_readers_do_not_schedule_another_delivery_pass() {
    let scenario = Scenario::login();
    let actor = scenario.actor(&scenario.sessions[0]).unwrap();
    let mut local = embedded::Local::default();
    local
        .report(&actor, scenario.steps[0].work.clone())
        .unwrap();
    assert!(local.take_changes());
    local.wait(&actor, 0).unwrap();
    local
        .keys(&actor, keys::Operation::State { key: None })
        .unwrap();
    assert!(!local.take_changes());
    local.keys(&actor, keys::Operation::End).unwrap();
    assert!(local.take_changes());
    assert!(!local.take_changes());
}
