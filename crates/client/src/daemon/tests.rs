//! Exercise the Unix socket, daemon and actual linked worktrees together.
//! Only the authenticated service is substituted here.
use super::*;
use crate::exchange;
use std::fs;
use std::io::Write;
use std::panic;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Instant;
use substate_protocol::comments::{self as notes, Anchor, Comment, Mine};
use substate_protocol::github::{Kind, Notice, Operation, Record, Status};
use substate_protocol::{
    Advice, Registration, Signal, Told, WorkingSet, diagnostics::Diagnostic, keys,
};

#[path = "../../../../tests/fixtures/worktrees.rs"]
mod worktrees;
use worktrees::{FILE, ORIGINAL, Repo};

#[derive(Clone)]
struct TestService {
    operations: Arc<Mutex<Vec<(SessionId, Operation)>>>,
    key_calls: Arc<Mutex<Vec<(SessionId, keys::Operation)>>>,
    record: Arc<Mutex<Option<keys::Record>>>,
    comments: Arc<Mutex<Vec<Comment>>>,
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
    // Seconds the daemon's clock is ahead, as slow ticks leave it.
    skew: Arc<AtomicU64>,
    held: Arc<Mutex<Vec<Held>>>,
    // Answer on the serving thread, as a service in the daemon's process.
    inline: bool,
    // Stall the daemon once a wait answers with a wake: the second clock
    // read after the answer comes past a listener's whole time to confirm.
    stall_wake: Arc<AtomicBool>,
    stall: Arc<AtomicU64>,
}

// The next call of a kind ("tick", "keys", "wait" or "report") waits for
// the test once it has started.
struct Held {
    call: &'static str,
    running: mpsc::Sender<()>,
    go: mpsc::Receiver<()>,
}

impl TestService {
    fn clock(&self) -> impl FnMut() -> Duration + Send + 'static {
        let real = session_clock().unwrap();
        let (skew, stall) = (self.skew.clone(), self.stall.clone());
        move || {
            let left =
                stall.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1));
            if left == Ok(1) {
                skew.fetch_add(REQUEST_TIMEOUT.as_secs() + 1, Ordering::Relaxed);
            }
            real() + Duration::from_secs(skew.load(Ordering::Relaxed))
        }
    }

    // Hold the next `call` until the sender sends or drops. The receiver
    // hears once it has started.
    fn hold(&self, call: &'static str) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (running, started) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        self.held.lock().unwrap().push(Held {
            call,
            running,
            go: wait,
        });
        (started, go)
    }

    // Whether this call was one held.
    fn held(&self, call: &str) -> bool {
        let held = {
            let mut holds = self.held.lock().unwrap();
            let index = holds.iter().position(|h| h.call == call);
            index.map(|index| holds.remove(index))
        };
        let Some(held) = held else {
            return false;
        };
        // A test that failed has dropped its ends: go on regardless.
        let _ = held.running.send(());
        let _ = held.go.recv();
        true
    }

    // Wake the daemon for a tick slower than a listener's whole time to
    // confirm, and do `during` while it runs.
    fn slow_tick(&self, during: impl FnOnce()) {
        let (started, go) = self.hold("tick");
        self.invalidate();
        started.recv_timeout(REQUEST_TIMEOUT).unwrap();
        during();
        go.send(()).unwrap();
    }

    fn publish(&self, id: &SessionId, position: u64) {
        *self.pending.lock().unwrap() = Some((
            id.clone(),
            Batch {
                failures: vec![],
                position,
                keys: vec![keys::Notice {
                    position,
                    kind: keys::Kind::Changed,
                    key: "test/stream".into(),
                    status: "updated".into(),
                    commit: None,
                    told: vec![],
                    messages: vec![],
                    deploy: None,
                    standing: false,
                    no_deploy: false,
                    detail: None,
                    link: None,
                }],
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
                comments: Arc::default(),
                no_app: Arc::default(),
                offline: Arc::default(),
                reject_wait: false,
                waits: Arc::default(),
                reads: None,
                opened: None,
                sender: Arc::default(),
                streams: Arc::default(),
                pending: Arc::default(),
                skew: Arc::default(),
                held: Arc::default(),
                inline: false,
                stall_wake: Arc::default(),
                stall: Arc::default(),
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

    // A held tick leaves the clock past a listener's whole time to confirm
    // and finds a change.
    fn take_changes(&mut self) -> bool {
        if !self.held("tick") {
            return false;
        }
        self.skew
            .fetch_add(REQUEST_TIMEOUT.as_secs() + 1, Ordering::Relaxed);
        true
    }

    fn worker(&self) -> Option<Box<dyn Service + Send>> {
        (!self.inline).then(|| Box::new(self.clone()) as Box<dyn Service + Send>)
    }
}

impl Service for TestService {
    fn keys(
        &mut self,
        actor: &Registration,
        op: keys::Operation,
    ) -> Result<Vec<keys::Record>, &'static str> {
        self.held("keys");
        op.validate()?;
        self.key_calls
            .lock()
            .unwrap()
            .push((actor.session.clone(), op.clone()));
        match op {
            keys::Operation::End | keys::Operation::Subscribe { .. } => Ok(vec![]),
            keys::Operation::Set {
                if_version: Some(42),
                ..
            } => Err("version conflict"),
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
            key: "substate/health/main".into(),
            head: "abcdef123".into(),
            status: Status::Red,
            position: 100,
        };
        match operation {
            Operation::State { key: Some(key) } if key == "push/missing" => return Ok(vec![]),
            Operation::State { key: Some(key) } => record.key = key,
            Operation::State { key: None } => {}
        }
        Ok(vec![record])
    }

    // One session's view: what it heard is what it was told and confirmed.
    fn comments(
        &mut self,
        _: &Registration,
        op: notes::Operation,
    ) -> Result<Vec<Comment>, &'static str> {
        op.validate()?;
        let notes::Operation::Near { paths, heard } = op else {
            return Err("unexpected comment operation");
        };
        let mut comments = self.comments.lock().unwrap();
        for h in heard {
            let comment = comments.iter_mut().find(|c| c.id == h.id).unwrap();
            let mine = comment.mine.get_or_insert(Mine {
                lines: false,
                asked: false,
                verdict: None,
                settled: false,
            });
            mine.lines |= h.lines;
            mine.asked |= h.asked;
        }
        let near = |c: &&Comment| paths.iter().any(|path| c.covers(path));
        Ok(comments.iter().filter(near).cloned().collect())
    }

    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str> {
        self.held("report");
        work.validate()?;
        self.reports.send((actor.session.clone(), work)).unwrap();
        Ok(1)
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        self.held("wait");
        self.waits.fetch_add(1, Ordering::Relaxed);
        // What a test publishes once it hears of this read is the next's.
        let pending = self.pending.lock().unwrap();
        if let Some(reads) = &self.reads {
            reads.send(after).unwrap();
        }
        if self.pairing_denied() {
            return Err(PAIRING_DENIED);
        }
        if self.offline.load(Ordering::Relaxed) {
            return Err("test service disconnected");
        }
        let batch = pending
            .as_ref()
            .filter(|(id, batch)| *id == actor.session && batch.position > after)
            .map(|(_, batch)| batch.clone());
        if batch.is_some() && self.stall_wake.swap(false, Ordering::Relaxed) {
            self.stall.store(2, Ordering::Relaxed);
        }
        Ok(batch)
    }
}

struct Server<'a> {
    home: &'a Home,
    thread: Option<thread::JoinHandle<io::Result<()>>>,
}

impl<'a> Server<'a> {
    fn start(dir: &Path, home: &'a Home, service: impl Connection + Send + 'static) -> Self {
        Self::with_clock(dir, home, service, session_clock().unwrap())
    }

    fn with_clock(
        dir: &Path,
        home: &'a Home,
        service: impl Connection + Send + 'static,
        clock: impl FnMut() -> Duration + Send + 'static,
    ) -> Self {
        let local = Home::open(dir.to_owned()).unwrap();
        let local = if home.is_embedded() {
            local.embedded()
        } else {
            local
        };
        let (ready, bound) = mpsc::channel();
        let thread = thread::spawn(move || {
            serve(local, clock, None, Mode::Fixture, |_| {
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
            json: false,
            labelled: false,
            joins: false,
            said: Box::default(),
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
        other: None,
        branch: None,
        repeat: false,
        rebase: false,
        pushed: false,
        waiting: false,
        build_on: None,
    };
    *service.pending.lock().unwrap() = Some((
        actor.clone(),
        Batch::told(name, 2, vec![Told::Advice(signal.clone())]),
    ));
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
            .contains("ahead of you in line")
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
        let moved = Signal {
            position: 3,
            ..signal.clone()
        };
        *batch = Batch::told(name, 3, vec![Told::Advice(moved)]);
    }
    assert!(
        server
            .session(Action::Read, name, &repo.main)
            .unwrap()
            .contains("ahead of you in line")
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
    assert!(events.iter().all(|d| d.mode == Mode::Fixture));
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
                json: false,
                labelled: false,
                joins: false,
                said: Box::default(),
            })
            .unwrap()
    };
    server.session(Action::End, name, &repo.main).unwrap();
    assert!(late(Action::Read).is_empty());
    assert!(
        server
            .send(Request::Status)
            .unwrap()
            .contains("active=0 waits=0")
    );
    server.session(Action::Start, name, &repo.linked).unwrap();
    assert!(late(Action::Read).is_empty());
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
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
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
fn a_confirmation_arriving_after_a_slow_tick_is_not_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (mut service, reports) = TestService::new();
    let (reads, cursors) = mpsc::channel();
    let (opened, connected) = mpsc::channel();
    service.reads = Some(reads);
    service.opened = Some(opened);
    let server = Server::with_clock(home.path(), &home, service.clone(), service.clock());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (id, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let stream = home.connect().unwrap().unwrap();
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
    let wait = Request::Session {
        guard: Some(id.clone()),
        fixture: false,
        action: Action::Wait,
        id: SessionId("a".into()),
        dir: repo.main.clone(),
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
    };
    send(&stream, &wait).unwrap();
    assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
    service.publish(&id, 7);
    // One slow tick finds the wake. The confirmation arrives during the next.
    service.slow_tick(|| {});
    let mut reader = std::io::BufReader::new(&stream);
    assert!(
        matches!(crate::read_reply(&mut reader).unwrap(), Reply::Wake(text) if text.contains("test/stream"))
    );
    service.slow_tick(|| send(&stream, &Request::Printed).unwrap());
    assert!(matches!(
        crate::read_reply(&mut reader).unwrap(),
        Reply::Done
    ));
    assert!(
        server
            .session(Action::Read, "a", &repo.main)
            .unwrap()
            .is_empty()
    );
    assert_eq!(cursors.try_iter().last(), Some(7));
}

#[test]
fn a_wake_sent_after_a_stall_still_has_its_time_to_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (mut service, reports) = TestService::new();
    let (opened, connected) = mpsc::channel();
    service.opened = Some(opened);
    // Answered on the serving thread, the stall comes between the wait's
    // answer and the wake leaving.
    service.inline = true;
    let server = Server::with_clock(home.path(), &home, service.clone(), service.clock());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (id, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let stream = home.connect().unwrap().unwrap();
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
    let wait = Request::Session {
        guard: Some(id.clone()),
        fixture: false,
        action: Action::Wait,
        id: SessionId("a".into()),
        dir: repo.main.clone(),
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
    };
    send(&stream, &wait).unwrap();
    // Saving before a wake leaves can stall past a listener's whole time
    // to confirm, as a full flush to disk on macOS can under load.
    service.stall_wake.store(true, Ordering::Relaxed);
    service.publish(&id, 7);
    service.invalidate();
    let mut reader = std::io::BufReader::new(&stream);
    let wake = crate::read_reply(&mut reader).unwrap();
    assert!(matches!(wake, Reply::Wake(text) if text.contains("test/stream")));
    // The daemon goes round again before the listener answers.
    server.send(Request::Status).unwrap();
    let _ = send(&stream, &Request::Printed);
    let done = crate::read_reply(&mut reader);
    assert!(matches!(done, Ok(Reply::Done)), "{:?}", done.err());
}

#[test]
fn a_slow_call_holds_up_only_its_own_session() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    thread::scope(|scope| {
        let (started, go) = service.hold("wait");
        let read = scope.spawn(|| server.session(Action::Read, "a", &repo.main));
        started.recv_timeout(REQUEST_TIMEOUT).unwrap();
        // Another session starts, and so reports, while a's wait is out.
        server.session(Action::Start, "b", &repo.linked).unwrap();
        go.send(()).unwrap();
        assert_eq!(read.join().unwrap().unwrap(), "");
    });
}

#[test]
fn a_start_outlasts_its_deadline_while_its_first_report_is_out() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, _reports) = TestService::new();
    let server = Server::with_clock(home.path(), &home, service.clone(), service.clock());
    thread::scope(|scope| {
        let (started, go) = service.hold("report");
        let start = scope.spawn(|| server.session(Action::Start, "a", &repo.main));
        started.recv_timeout(REQUEST_TIMEOUT).unwrap();
        // The start's time runs out while the service answers, and the
        // daemon goes round meanwhile.
        service
            .skew
            .fetch_add(REQUEST_TIMEOUT.as_secs() + 1, Ordering::Relaxed);
        server.send(Request::Status).unwrap();
        go.send(()).unwrap();
        assert_eq!(start.join().unwrap().unwrap(), "");
    });
}

#[test]
fn a_stop_waits_for_the_calls_out() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    // Connected first, the daemon has taken it in before the command.
    let stop = home.connect().unwrap().unwrap();
    stop.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
    let read = Action::Keys(keys::Operation::State {
        key: Some("test/stop".into()),
    });
    thread::scope(|scope| {
        let (started, go) = service.hold("keys");
        let command = scope.spawn(|| server.session(read, "a", &repo.main));
        started.recv_timeout(REQUEST_TIMEOUT).unwrap();
        // The stop waits to be read before the command's answer exists,
        // and a peer comes before an answer.
        send(&stop, &Request::Stop).unwrap();
        go.send(()).unwrap();
        assert!(command.join().unwrap().is_ok());
        let mut reader = std::io::BufReader::new(&stop);
        assert!(matches!(crate::read_reply(&mut reader), Ok(Reply::Done)));
    });
}

/// An answered wait with no comments near.
fn woken(batch: Result<Option<Batch>, &'static str>) -> Woken {
    let (paths, heard) = (vec![], vec![]);
    Woken {
        batch,
        near: (notes::Operation::Near { paths, heard }, Ok(vec![])),
        heard: vec![],
    }
}

#[test]
fn a_peer_sets_no_deadline_while_the_service_answers_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::new();
    let (service, _reports) = TestService::new();
    let calls = Calls::new().unwrap();
    let mut daemon = Daemon {
        scenario: None,
        live: Live::default(),
        service: service.clone(),
        names: Names::new(calls.waker()),
        comments: Comments::default(),
        deploys: Deploys::default(),
        calls,
        state: State::load(&dir.path().join("live.json"), None, Duration::ZERO).unwrap(),
        path: None,
        trace: Trace::new(Mode::SubstateOnly, Duration::ZERO),
        added: false,
    };
    let id = SessionId("a".into());
    let (live, state) = (&mut daemon.live, &mut daemon.state);
    live.register(state, &Action::Start, &id, &repo.main)
        .unwrap();
    let actor = state.sessions[&id].binding.as_ref().unwrap().actor.clone();
    let (stream, _client) = UnixStream::pair().unwrap();
    let mut peer = Peer::new(stream, 1, Duration::ZERO).unwrap();
    peer.subscription = Some(Subscription {
        id,
        action: Action::Start,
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
        adds: false,
    });
    let peers = std::slice::from_ref(&peer);
    let late = REQUEST_TIMEOUT * 2;
    assert_eq!(
        daemon.deadline(peers, late, None, None),
        Some(REQUEST_TIMEOUT)
    );
    let (started, go) = service.hold("wait");
    let wait = |service: &mut dyn Service, actor: &Registration| service.wait(actor, 0);
    let answer = |batch| Answer::Peer(1, ForPeer::Batch(woken(batch)));
    let call = daemon
        .calls
        .start(&mut daemon.service, &actor, wait, answer);
    assert!(call.is_none());
    started.recv_timeout(REQUEST_TIMEOUT).unwrap();
    // Its passed deadline would otherwise wake the daemon at once, again.
    assert_eq!(daemon.deadline(peers, late, None, None), None);
    go.send(()).unwrap();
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
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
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
    let (service, rx) = TestService::new();
    let mut inline = TestService {
        inline: true,
        ..service.clone()
    };
    let mut calls = Calls::new().unwrap();
    let mut calls = Asker {
        service: &mut inline,
        calls: &mut calls,
    };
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
    live.tick(&mut state, &mut calls, &mut trace, Duration::ZERO);
    rx.try_recv().expect("initial report");
    let grace_end = state.sessions[&id].away_at().unwrap();
    assert_eq!(live.deadline(&state, Duration::ZERO), Some(grace_end));
    for now in [grace_end / 2, grace_end, grace_end * 2] {
        live.tick(&mut state, &mut calls, &mut trace, now);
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
fn a_landing_already_in_the_sessions_history_is_not_told() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let server = Server::start(&location, &home, service.clone());
    let repo = Repo::new();
    let run = |action| server.session(action, "a", &repo.main).unwrap();
    run(Action::Start);
    let (actor, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    let landed = |position, head: String| {
        let notice = Notice {
            position,
            kind: Kind::Landed,
            head,
            branch: "main".into(),
            path: Some(FILE.into()),
            lines: None,
        };
        let batch = Batch::told("a", position, vec![Told::GitHub(notice)]);
        *service.pending.lock().unwrap() = Some((actor.clone(), batch));
    };
    let head = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo.main)
        .output()
        .unwrap();
    landed(2, String::from_utf8(head.stdout).unwrap().trim().into());
    assert_eq!(run(Action::Read), "");
    landed(3, "f".repeat(40));
    assert!(run(Action::Read).contains("fffffff landed on main"));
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
        kind: Kind::Green,
        head: "fedcba98765".into(),
        branch: "private-branch".into(),
        path: None,
        lines: None,
    };
    // A note alone waits for a wake.
    let batch = Batch::told(name, 2, vec![Told::GitHub(note.clone())]);
    *service.pending.lock().unwrap() = Some((actor.clone(), batch));
    assert_eq!(run(Action::Read), "");
    let landed = Notice {
        position: 3,
        kind: Kind::Landed,
        path: Some(FILE.into()),
        ..note.clone()
    };
    let mut batch = Batch::told(name, 5, vec![Told::GitHub(note), Told::GitHub(landed)]);
    batch.position = 5;
    *service.pending.lock().unwrap() = Some((actor, batch));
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
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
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
    assert!(output.lines().last().unwrap().contains("green again"));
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

fn stored() -> keys::Record {
    keys::Record {
        key: "build/sim".into(),
        value: None,
        status: "ready".into(),
        commit: None,
        version: 2,
        position: 9,
        link: None,
        detail: None,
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

const DEPLOY_COMMIT: &str = "2170fde123456789012345678901234567890abc";

fn seed_deployment(service: &TestService, key: &str) {
    *service.record.lock().unwrap() = Some(keys::Record {
        key: key.into(),
        status: "ready".into(),
        commit: Some(DEPLOY_COMMIT.into()),
        detail: Some("deployed".into()),
        link: Some("https://example.test".into()),
        ..stored()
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
        *service.pending.lock().unwrap() = Some((actor.clone(), changed(key)));
        service.invalidate();
        let output = waiter.join().unwrap().unwrap();
        assert!(output.contains(key) && output.contains("ready"));
    });
    let calls = service.key_calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(_, op)| matches!(op, keys::Operation::Subscribe { .. }))
            .count(),
        1
    );
    let mut expected = watch(&[key, "test/build"]);
    if let keys::Operation::Subscribe { read, .. } = &mut expected {
        read.insert(key.into(), stored().version);
    }
    assert!(calls.contains(&(actor, expected)));
    verify_key_diagnostics(&server, key);
}

#[test]
fn a_watch_names_the_versions_the_session_read() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, service.clone());
    let send = |words: &[&str]| server.send(watching(words, true, &repo.main));
    send(&["start"]).unwrap();
    let (actor, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    for key in ["deploy/web", "test/login"] {
        seed_deployment(&service, key);
        send(&["read", key]).unwrap();
    }
    *service.pending.lock().unwrap() = Some((actor, changed("deploy/web")));
    // Only the keys it watches: the service need not know the rest.
    send(&["watch", "deploy/*"]).unwrap();
    let calls = service.key_calls.lock().unwrap();
    let Some((_, keys::Operation::Subscribe { read, .. })) = calls.last() else {
        panic!("{calls:?}");
    };
    assert_eq!(*read, [("deploy/web".into(), stored().version)].into());
}

/// The notice of a key's change, as the service hands it to a listener.
fn changed(key: &str) -> Batch {
    Batch {
        keys: vec![keys::Notice {
            position: 8,
            kind: keys::Kind::Changed,
            key: key.into(),
            status: "ready".into(),
            commit: None,
            told: vec![],
            messages: vec![],
            deploy: None,
            standing: false,
            no_deploy: false,
            detail: None,
            link: None,
        }],
        failures: vec![],
        position: 10,
    }
}

/// What `substate watch` sends: with `joins`, its keys go to a listener
/// that already runs.
fn watching(words: &[&str], joins: bool, dir: &Path) -> Request {
    Request::Session {
        guard: None,
        action: Action::parse(words).unwrap(),
        id: SessionId("watcher".into()),
        dir: dir.to_owned(),
        fixture: false,
        json: false,
        labelled: false,
        joins,
        said: Box::default(),
    }
}

fn wait_for_listeners(server: &Server, count: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let expected = format!("waits={count} ");
    while !server.send(Request::Status).unwrap().contains(&expected) {
        assert!(Instant::now() < deadline, "expected {count} listeners");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_named_key_joins_the_running_listener_which_hears_what_it_holds() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, service.clone());
    let send = |words: &[&str]| server.send(watching(words, true, &repo.main));
    send(&["start"]).unwrap();
    let (actor, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let key = "deploy/web";
    thread::scope(|scope| {
        let listener = scope.spawn(|| send(&["watch"]));
        wait_for_listeners(&server, 1);
        let (asked, go) = service.hold("keys");
        let adding = scope.spawn(|| send(&["watch", key]));
        asked.recv_timeout(REQUEST_TIMEOUT).unwrap();
        // No event from the service says that the key holds something, and
        // the listener reads nothing while this call is out: a read still
        // under way would end it before the key joins.
        *service.pending.lock().unwrap() = Some((actor.clone(), changed(key)));
        go.send(()).unwrap();
        let said = adding.join().unwrap().unwrap();
        assert!(said.contains("already running for watcher"), "{said}");
        let woken = listener.join().unwrap().unwrap();
        assert!(woken.contains(key) && woken.contains("ready"), "{woken}");
    });
    wait_for_listeners(&server, 0);
}

#[test]
fn a_wake_or_a_new_branch_makes_what_a_session_is_doing_old() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, service.clone());
    let says = |words: &[&str], text: &str| {
        let mut request = watching(words, false, &repo.main);
        if let Request::Session { said, .. } = &mut request {
            said.doing = Some(text.into());
        }
        server.send(request).unwrap()
    };
    // The first report that says `text`, and that it is old or isn't.
    let reported = |text: &str, past: bool| loop {
        let (actor, work) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
        if work.doing.is_some_and(|d| d.text == text && d.past == past) {
            return actor;
        }
    };
    let old = || {
        let status = server.send(Request::WatchStatus(SessionId("watcher".into())));
        let status: crate::listener::Status = serde_json::from_str(&status.unwrap()).unwrap();
        status.old_line
    };
    says(&["start"], "Fix the test");
    let actor = reported("Fix the test", false);
    assert_eq!(old(), None);
    *service.pending.lock().unwrap() = Some((actor, changed("deploy/web")));
    says(&["watch", "deploy/web"], "Wait for web");
    reported("Wait for web", true);
    assert_eq!(old().as_deref(), Some("Wait for web"));
    // A line that comes right after a switch is of the new branch.
    worktrees::git(&repo.main, &["switch", "-qc", "next"]);
    says(&["start"], "Begin the next");
    reported("Begin the next", false);
    worktrees::git(&repo.main, &["switch", "-qc", "another"]);
    reported("Begin the next", true);
}

#[test]
fn a_named_key_takes_over_for_a_program_that_needs_the_wakes() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, _reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(home.path(), &home, service);
    let send = |words: &[&str], joins| server.send(watching(words, joins, &repo.main));
    send(&["start"], false).unwrap();
    thread::scope(|scope| {
        // With no listener to join, a named watch is the listener.
        let listener = scope.spawn(|| send(&["watch", "test/build"], true));
        wait_for_listeners(&server, 1);
        let newer = scope.spawn(|| send(&["watch", "test/lint"], false));
        assert_eq!(listener.join().unwrap().unwrap(), "");
        wait_for_listeners(&server, 1);
        send(&["end"], false).unwrap();
        let _ = newer.join().unwrap();
    });
}

fn verify_custom_listing(
    service: &TestService,
    key: &str,
    run: &impl Fn(&[&str]) -> io::Result<String>,
) {
    let status = run(&["keys"]).unwrap();
    assert!(status.contains(key) && !status.contains("GitHub"));
    assert!(status.contains("ready at 2170fde") && !status.contains(DEPLOY_COMMIT));
    assert!(status.contains("version=2"));
    let detail = run(&["read", key]).unwrap();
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
    ])
    .unwrap();
    assert!(matches!(
        service.key_calls.lock().unwrap().last(),
        Some((_, keys::Operation::Set { commit: Some(id), if_version: Some(1), .. }))
            if id == DEPLOY_COMMIT
    ));
    assert!(line.contains("detail=deployed") && line.contains("https://example.test"));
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
fn registration_lookup_only_reads_the_existing_worktree_registration() {
    let dir = tempfile::tempdir().unwrap();
    let location = dir.path().join("home");
    let home = Home::open(location.clone()).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let server = Server::start(&location, &home, service.clone());
    let name = "private";
    let lookup = |dir: &Path| {
        server.send(Request::Registration {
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
    let only = |dir: &Path| {
        let checkout = substate_observation::discover(dir).unwrap();
        server.send(Request::OnlySession { checkout }).unwrap()
    };
    assert_eq!(only(&repo.main), actor.0);
    assert_eq!(only(&repo.linked), "");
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

fn watch(keys: &[&str]) -> keys::Operation {
    keys::Operation::Subscribe {
        keys: keys.iter().map(|key| (*key).into()).collect(),
        heard: vec![],
        read: Default::default(),
        once: false,
    }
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
    let op = watch(&[key, "deploy/prod"]);
    let expected = (actor.clone(), op.clone());
    thread::scope(|scope| {
        let waiter = scope.spawn(|| server.session(Action::Keys(op), "a", &repo.main));
        let calls = [expected.clone(), expected];
        // A failed check would leave the waiter blocked, and the scope with
        // it: stop the daemon to end it, then fail.
        let checks = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
            service.invalidate();
            assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
            assert_eq!(*service.key_calls.lock().unwrap(), calls[..1]);
            service.expire();
            connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
            // The subscription goes back on a call thread, and the wait
            // follows its answer: only then has the service heard it.
            assert_eq!(cursors.recv_timeout(REQUEST_TIMEOUT).unwrap(), 0);
            assert_eq!(*service.key_calls.lock().unwrap(), calls);
            *service.pending.lock().unwrap() = Some((actor, changed(key)));
            service.invalidate();
        }));
        if let Err(failure) = checks {
            let _ = server.send(Request::Stop);
            panic::resume_unwind(failure);
        }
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
            json: false,
            labelled: false,
            joins: false,
            said: Box::default(),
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
    assert_eq!(view.ranges, vec![vec![[2, 3]]]);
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
    let repo = repo_with_origin();
    let server = Server::start(home.path(), &home, embedded::Local::default());
    // a's branch is pushed as it stands, so it goes first.
    let git = |args: &[&str]| worktrees::git(&repo.linked, args);
    fs::write(repo.linked.join(FILE), ORIGINAL.replace("two", "first"))?;
    git(&["commit", "-qam", "first"]);
    git(&["update-ref", "refs/remotes/origin/topic", "HEAD"]);
    git(&["branch", "--set-upstream-to", "origin/topic"]);
    server.session(Action::Start, "a", &repo.linked)?;
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "second"))?;
    server.session(Action::Start, "b", &repo.main)?;
    // Going first rides along with A's next wake: nothing to read yet.
    assert!(server.session(Action::Read, "a", &repo.linked)?.is_empty());
    assert!(
        server
            .session(Action::Read, "b", &repo.main)?
            .contains("is ahead of you in line")
    );

    thread::scope(|scope| -> io::Result<()> {
        // A listener in another worktree of the repository can wait for b.
        let waiter = scope.spawn(|| server.session(Action::Wait, "b", &repo.linked));
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        while !server.send(Request::Status)?.contains("waits=1") {
            assert!(Instant::now() < deadline, "wait did not register");
            thread::yield_now();
        }
        git(&["reset", "-q", "--hard", &repo.base]);
        assert!(waiter.join().unwrap()?.contains("resume."));
        Ok(())
    })?;
    assert!(server.session(Action::Read, "b", &repo.main)?.is_empty());
    // An agent tells for its session b from another of its worktrees, and
    // still can't end b from there.
    let tell = keys::Operation::Tell {
        to: "a".into(),
        text: "b caps posts at 10 a day".into(),
    };
    server.session(Action::Keys(tell), "b", &repo.linked)?;
    assert!(server.session(Action::End, "b", &repo.linked).is_err());
    let heard = server.session(Action::Read, "a", &repo.linked)?;
    assert!(
        heard.contains("(session b) tells you: b caps posts at 10 a day"),
        "{heard}"
    );
    server.session(Action::End, "a", &repo.linked)?;
    server.session(Action::End, "b", &repo.main)?;
    assert!(server.send(Request::Status)?.contains("active=0 waits=0"));
    Ok(())
}

// Another session's deploy waits for the next wake; the session's own wakes
// it, and once told, the next deploy with the same work doesn't.
#[test]
fn a_deploy_wakes_a_session_only_with_work_it_landed() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let (service, reports) = TestService::new();
    let repo = Repo::new();
    let commit = |text: &str| {
        fs::write(repo.main.join("landed.txt"), text).unwrap();
        worktrees::git(&repo.main, &["add", "landed.txt"]);
        worktrees::git(&repo.main, &["commit", "-qm", text]);
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo.main)
            .output()
            .unwrap();
        String::from_utf8(head.stdout).unwrap().trim().to_owned()
    };
    let (theirs, ours, later) = (commit("theirs"), commit("ours"), commit("later"));
    let server = Server::start(home.path(), &home, service.clone());
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (actor, _) = reports.recv_timeout(Duration::from_secs(5)).unwrap();
    let publish = |position, key: &str, commit: &str, deploy: bool| {
        let deploy = deploy.then(|| keys::Deploy {
            live: true,
            landed: vec![ours.clone()],
        });
        let mut batch = changed(key);
        batch.position = position;
        let notice = &mut batch.keys[0];
        (notice.position, notice.status) = (position, "deployed".into());
        (notice.commit, notice.deploy) = (Some(commit.into()), deploy);
        *service.pending.lock().unwrap() = Some((actor.clone(), batch));
    };
    let read = || server.session(Action::Read, "a", &repo.main).unwrap();
    publish(1, "deploy/web", &theirs, true);
    assert_eq!(read(), "");
    publish(2, "deploy/web", &ours, true);
    assert!(read().contains("deploy/web changed"));
    publish(3, "deploy/web", &later, true);
    assert_eq!(read(), "");
    // Another target hasn't been told of this work yet.
    publish(4, "deploy/api", &later, true);
    assert!(read().contains("deploy/api changed"));
    // A commit this checkout lacks can't be judged, nor a plain key.
    publish(5, "deploy/edge", &"f".repeat(40), true);
    assert!(read().contains("deploy/edge changed"));
    publish(6, "deploy/web", &theirs, false);
    assert!(read().contains("deploy/web changed"));
}

#[test]
fn a_removed_name_another_worktree_uses_wakes_both_once() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let home = Home::open(dir.path().join("home"))?.embedded();
    let repo = repo_with_origin();
    let git = |args: &[&str]| worktrees::git(&repo.main, args);
    fs::write(repo.main.join("rule.ts"), "export const LISTED = 1;\n")?;
    git(&["add", "."]);
    git(&["commit", "-qm", "rule"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["switch", "-qc", "alice"]);
    worktrees::git(&repo.linked, &["reset", "-q", "--hard", "origin/main"]);
    fs::write(repo.linked.join("feature.ts"), "run(LISTED);\n")?;
    worktrees::git(&repo.linked, &["add", "."]);
    let server = Server::start(home.path(), &home, embedded::Local::default());
    server.session(Action::Start, "a", &repo.main)?;
    server.session(Action::Start, "b", &repo.linked)?;

    thread::scope(|scope| -> io::Result<()> {
        let waiter = scope.spawn(|| server.session(Action::Wait, "b", &repo.linked));
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        while !server.send(Request::Status)?.contains("waits=1") {
            assert!(Instant::now() < deadline, "wait did not register");
            thread::yield_now();
        }
        fs::write(repo.main.join("rule.ts"), "export const other = 1;\n")?;
        let woken = waiter.join().unwrap()?;
        assert!(
            woken.starts_with("alice (session a) removes LISTED, which your work uses."),
            "{woken}"
        );
        Ok(())
    })?;
    let read = server.session(Action::Read, "a", &repo.main)?;
    assert!(
        read.starts_with("You removed LISTED, which topic (session b) still uses."),
        "{read}"
    );
    // Each has been told: the same clash is not said again.
    assert!(server.session(Action::Read, "a", &repo.main)?.is_empty());
    assert!(server.session(Action::Read, "b", &repo.linked)?.is_empty());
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

/// A comment another session wrote on `path`, on these lines at `commit`.
fn comment(id: u64, path: &str, lines: Option<(u32, u32)>, commit: &str, text: &str) -> Comment {
    Comment {
        id,
        version: 1,
        path: path.into(),
        anchor: lines.map(|(start, end)| Anchor {
            lines: substate_protocol::Lines {
                start: start.try_into().unwrap(),
                end: end.try_into().unwrap(),
            },
            commit: commit.into(),
        }),
        text: text.into(),
        by: Some("author".into()),
        own: false,
        at: 0,
        until: notes::Until::Deleted,
        heard: 0,
        helped: 0,
        unneeded: 0,
        disputed: None,
        mine: None,
    }
}

// The file's and the directory's ride along or are read before a push; the
// one on lines wakes once the session changes those lines, and only then.
#[test]
fn a_comment_wakes_the_session_that_changes_its_lines() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let repo = Repo::new();
    let (service, reports) = TestService::new();
    *service.comments.lock().unwrap() = vec![
        comment(1, "src/", None, &repo.base, "No default exports."),
        comment(2, FILE, None, &repo.base, "Generated by gen.ts."),
        comment(3, FILE, Some((6, 6)), &repo.base, "Six must stay last."),
        comment(4, "docs/", None, &repo.base, "Plain words."),
    ];
    let server = Server::start(home.path(), &home, service.clone());
    let edit = |from: &str, to: &str| {
        fs::write(repo.main.join(FILE), ORIGINAL.replace(from, to)).unwrap();
    };
    edit("one", "edited");
    server.session(Action::Start, "a", &repo.main).unwrap();
    reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    thread::scope(|scope| {
        let waiter = scope.spawn(|| server.session(Action::Wait, "a", &repo.main));
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        while !server.send(Request::Status).unwrap().contains("waits=1") {
            assert!(Instant::now() < deadline, "wait did not register");
            thread::yield_now();
        }
        // Elsewhere in the file it only listens on.
        edit("two", "edited");
        reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
        assert!(!waiter.is_finished());
        edit("six", "edited");
        let woken = waiter.join().unwrap().unwrap();
        let lines: Vec<&str> = woken.lines().collect();
        assert_eq!(lines.len(), 3, "{woken}");
        assert!(
            lines[0].contains("c3 on src/file with spaces line 6, which you are changing: Six")
        );
        assert!(lines[1].contains("c2 on src/file with spaces: Generated"));
        assert!(lines[2].contains("c1 on src/: No default"));
    });
}

#[test]
fn what_became_of_a_heard_comment_is_asked_once_before_a_push() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let repo = Repo::new();
    let (service, reports) = TestService::new();
    *service.comments.lock().unwrap() = vec![
        comment(1, "src/", None, &repo.base, "No default exports."),
        comment(3, FILE, Some((6, 6)), &repo.base, "Six must stay last."),
    ];
    let server = Server::start(home.path(), &home, service.clone());
    fs::write(repo.main.join(FILE), ORIGINAL.replace("six", "edited")).unwrap();
    server.session(Action::Start, "a", &repo.main).unwrap();
    reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    let read = || server.session(Action::Read, "a", &repo.main).unwrap();
    assert!(read().contains("Six must stay last."));
    let asked = read();
    assert!(!asked.contains("Six must"), "{asked}");
    assert!(asked.contains("You heard c1 and c3."), "{asked}");
    assert!(asked.contains("changed the lines c3 is about"), "{asked}");
    assert_eq!(read(), "");
    drop(server);
    let server = Server::start(home.path(), &home, service);
    let again = server.session(Action::Read, "a", &repo.main).unwrap();
    assert_eq!(again, "", "a restart repeats nothing");
}

#[test]
fn a_disputed_comment_is_shown_and_wakes_no_one() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let repo = Repo::new();
    let (service, reports) = TestService::new();
    let mut disputed = comment(1, FILE, Some((2, 2)), &repo.base, "It never retries.");
    disputed.disputed = Some("It retries twice.".into());
    let mut mine = comment(2, FILE, Some((2, 2)), &repo.base, "Mine.");
    mine.own = true;
    *service.comments.lock().unwrap() = vec![disputed, mine];
    let server = Server::start(home.path(), &home, service.clone());
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "edited")).unwrap();
    server.session(Action::Start, "a", &repo.main).unwrap();
    let (actor, _) = reports.recv_timeout(REQUEST_TIMEOUT).unwrap();
    thread::scope(|scope| {
        let waiter = scope.spawn(|| server.session(Action::Wait, "a", &repo.main));
        while !server.send(Request::Status).unwrap().contains("waits=1") {
            thread::yield_now();
        }
        // It rides along with a wake that comes for another reason.
        service.publish(&actor, 5);
        service.invalidate();
        let woken = waiter.join().unwrap().unwrap();
        assert!(woken.starts_with("test/stream changed"), "{woken}");
        assert!(woken.contains("It never retries. Disputed, another session says: It retries"));
        assert!(
            !woken.contains("Mine."),
            "an author hears nothing of its own"
        );
    });
}

#[test]
fn a_computers_name_is_offered_until_taken_and_not_forever() {
    let attempts = |taken_at: usize| {
        let (mut tries, mut slept) = (0, vec![]);
        super::persist(
            [2, 10],
            |pause| slept.push(pause.as_secs()),
            || {
                tries += 1;
                if tries == taken_at { Ok(()) } else { Err(()) }
            },
        );
        (tries, slept)
    };
    assert_eq!(attempts(1), (1, vec![]));
    assert_eq!(attempts(2), (2, vec![2]));
    assert_eq!(attempts(9), (3, vec![2, 10]));
}
