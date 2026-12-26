//! Exercise the Unix socket, daemon and actual linked worktrees together.
//! Only the authenticated service is substituted here.
use super::*;
use crate::exchange;
use crate::listener::Replies;
use std::fs;
use std::io::Write;
use std::ops::Deref;
use std::panic;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::Instant;
use substate_protocol::comments::{self as notes, Anchor, Comment, Mine};
use substate_protocol::github::{Kind, Notice, Operation, Record, Status};
use substate_protocol::{
    Advice, Registration, Signal, Told, WorkingSet, diagnostics::Diagnostic, keys,
};
use substate_testkit::keys::{With, tell, watch};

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
    // Hears the position each wait reads after, and each stream opened.
    reads: mpsc::Sender<u64>,
    opened: mpsc::Sender<()>,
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

    fn new() -> (Self, Heard) {
        let (reports, heard) = mpsc::channel();
        let (reads, cursors) = mpsc::channel();
        let (opened, connected) = mpsc::channel();
        let service = Self {
            operations: Arc::default(),
            key_calls: Arc::default(),
            record: Arc::default(),
            comments: Arc::default(),
            no_app: Arc::default(),
            offline: Arc::default(),
            reject_wait: false,
            waits: Arc::default(),
            reads,
            opened,
            sender: Arc::default(),
            streams: Arc::default(),
            pending: Arc::default(),
            skew: Arc::default(),
            held: Arc::default(),
            inline: false,
            stall_wake: Arc::default(),
            stall: Arc::default(),
            reports,
        };
        let heard = Heard {
            reports: Mutex::new(heard),
            cursors: Mutex::new(cursors),
            connected: Mutex::new(connected),
        };
        (service, heard)
    }

    /// What the session is told the next time it is asked for.
    fn tells(&self, id: &SessionId, batch: Batch) {
        *self.pending.lock().unwrap() = Some((id.clone(), batch));
    }

    /// The same, and the service says that something changed.
    fn wakes(&self, id: &SessionId, batch: Batch) {
        self.tells(id, batch);
        self.invalidate();
    }

    fn waits(&self) -> usize {
        self.waits.load(Ordering::Relaxed)
    }

    fn calls(&self) -> MutexGuard<'_, Vec<(SessionId, keys::Operation)>> {
        self.key_calls.lock().unwrap()
    }

    /// The watches it was sent, by whom.
    fn subscriptions(&self) -> Vec<(SessionId, keys::Operation)> {
        let watches = |op: &keys::Operation| matches!(op, keys::Operation::Subscribe { .. });
        let calls = self.calls();
        calls
            .iter()
            .filter(|(_, op)| watches(op))
            .cloned()
            .collect()
    }
}

/// What the service hears from the daemon, in order.
struct Heard {
    reports: Mutex<mpsc::Receiver<(SessionId, WorkingSet)>>,
    cursors: Mutex<mpsc::Receiver<u64>>,
    connected: Mutex<mpsc::Receiver<()>>,
}

impl Heard {
    #[track_caller]
    fn next(&self) -> (SessionId, WorkingSet) {
        let reports = self.reports.lock().unwrap();
        reports.recv_timeout(Duration::from_secs(8)).unwrap()
    }

    /// Whether every report has been taken.
    fn no_report(&self) -> bool {
        self.reports.lock().unwrap().try_recv().is_err()
    }

    /// The position the next wait reads after.
    #[track_caller]
    fn cursor(&self) -> u64 {
        let cursors = self.cursors.lock().unwrap();
        cursors.recv_timeout(REQUEST_TIMEOUT).unwrap()
    }

    /// Those that waits have read after since.
    fn cursors(&self) -> Vec<u64> {
        self.cursors.lock().unwrap().try_iter().collect()
    }

    #[track_caller]
    fn connected(&self) {
        let connected = self.connected.lock().unwrap();
        connected.recv_timeout(REQUEST_TIMEOUT).unwrap();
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
        self.opened.send(()).unwrap();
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
        self.reads.send(after).unwrap();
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

/// The session most tests start, whose name nothing may show.
const NAME: &str = "private-session";

/// Edits the file in the session's worktree, where nothing else changed.
fn edit(repo: &Repo, from: &str, to: &str) {
    fs::write(repo.main.join(FILE), ORIGINAL.replace(from, to)).unwrap();
}

/// A daemon for one repository.
struct Server {
    home: Home,
    repo: Arc<Repo>,
    thread: Option<thread::JoinHandle<io::Result<()>>>,
}

/// A command for a session, as the client sends it.
fn command(action: Action, name: &str, dir: &Path) -> Request {
    Request::Session {
        guard: None,
        action,
        id: SessionId(name.to_owned()),
        dir: dir.to_owned(),
        fixture: false,
        json: false,
        labelled: false,
        joins: false,
        said: Box::default(),
    }
}

/// The same, only for the registration that the client knew.
fn guarded(action: Action, id: &SessionId, dir: &Path) -> Request {
    let mut request = command(action, NAME, dir);
    if let Request::Session { guard, .. } = &mut request {
        *guard = Some(id.clone());
    }
    request
}

impl Server {
    /// `home` is opened again for the daemon, which may be embedded.
    fn start(
        home: Home,
        repo: &Arc<Repo>,
        service: impl Connection + Send + 'static,
        clock: impl FnMut() -> Duration + Send + 'static,
    ) -> Self {
        let local = Home::open(home.path().to_owned()).unwrap();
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
            repo: repo.clone(),
            thread: Some(thread),
        }
    }

    fn connect(&self) -> UnixStream {
        let stream = self.home.client(false).unwrap().unwrap();
        let limit = Some(Duration::from_secs(8));
        stream.set_read_timeout(limit).unwrap();
        stream
    }

    fn send(&self, command: Request) -> io::Result<String> {
        let mut output = vec![];
        exchange(self.connect(), command, &mut output)?;
        Ok(String::from_utf8(output).unwrap())
    }

    fn session(&self, action: Action, name: &str, dir: &Path) -> io::Result<String> {
        self.send(command(action, name, dir))
    }

    /// A command of the session, in the worktree it started in.
    #[track_caller]
    fn run(&self, action: Action) -> String {
        self.session(action, NAME, &self.repo.main).unwrap()
    }

    #[track_caller]
    fn read(&self) -> String {
        self.run(Action::Read)
    }

    #[track_caller]
    fn status(&self) -> String {
        self.send(Request::Status).unwrap()
    }

    #[track_caller]
    fn until(&self, expected: &str) {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        while !self.status().contains(expected) {
            assert!(Instant::now() < deadline, "never {expected}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// What a listener prints: it waits before `during` starts, and
    /// something in there wakes it.
    #[track_caller]
    fn woken(&self, listen: Request, during: impl FnOnce()) -> String {
        thread::scope(|scope| {
            let listener = scope.spawn(|| self.send(listen));
            self.until("waits=1 ");
            // A failed check would leave the listener blocked, and the scope
            // with it: stop the daemon to end it, then fail.
            if let Err(failure) = panic::catch_unwind(panic::AssertUnwindSafe(during)) {
                let _ = self.send(Request::Stop);
                panic::resume_unwind(failure);
            }
            listener.join().unwrap().unwrap()
        })
    }

    /// The same for the session's own listener.
    #[track_caller]
    fn wakes_to(&self, during: impl FnOnce()) -> String {
        self.woken(command(Action::Wait, NAME, &self.repo.main), during)
    }

    fn diagnostics(&self) -> Vec<Diagnostic> {
        self.send(Request::Diagnostics)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// How often it noted this.
    fn noted(&self, event: Event, position: u64) -> usize {
        let log = self.diagnostics();
        log.iter()
            .filter(|d| (d.event, d.position) == (event, position))
            .count()
    }

    /// Fails if what it notes for us names any of these.
    #[track_caller]
    fn keeps_private(&self, names: &[&str]) {
        let log = self.send(Request::Diagnostics).unwrap();
        for name in names {
            assert!(!log.contains(name), "{name}");
        }
    }
}

impl Server {
    fn stops(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        if let Ok(Some(stream)) = self.home.client(false) {
            let _ = exchange(stream, Request::Stop, &mut vec![]);
        }
        thread.join().unwrap().unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stops();
    }
}

/// A daemon, its repository and the service it reports to.
struct Lab {
    server: Option<Server>,
    service: TestService,
    heard: Heard,
    repo: Arc<Repo>,
    dir: tempfile::TempDir,
}

impl Deref for Lab {
    type Target = Server;

    fn deref(&self) -> &Server {
        self.server.as_ref().unwrap()
    }
}

impl Lab {
    fn new() -> Self {
        Self::with(Repo::new(), |_| ())
    }

    fn with(repo: Repo, change: impl FnOnce(&mut TestService)) -> Self {
        let (mut service, heard) = TestService::new();
        change(&mut service);
        let mut lab = Self {
            server: None,
            service,
            heard,
            repo: Arc::new(repo),
            dir: tempfile::tempdir().unwrap(),
        };
        lab.serve();
        lab
    }

    fn home(&self) -> Home {
        Home::open(self.dir.path().join("home")).unwrap()
    }

    fn serve(&mut self) {
        let (service, clock) = (self.service.clone(), self.service.clock());
        self.server = Some(Server::start(self.home(), &self.repo, service, clock));
    }

    fn stop(&mut self) {
        self.server = None;
    }

    fn restart(&mut self) {
        self.stop();
        self.serve();
    }

    /// Starts a session, and what it reports first.
    #[track_caller]
    fn start(&self, name: &str, dir: &Path) -> (SessionId, WorkingSet) {
        self.session(Action::Start, name, dir).unwrap();
        self.heard.next()
    }

    /// Runs `act` while the service holds its next `call`, which it answers
    /// once `meanwhile` is done.
    #[track_caller]
    fn holding<T: Send>(
        &self,
        call: &'static str,
        act: impl FnOnce() -> T + Send,
        meanwhile: impl FnOnce(),
    ) -> T {
        thread::scope(|scope| {
            let (started, go) = self.service.hold(call);
            let acting = scope.spawn(act);
            started.recv_timeout(REQUEST_TIMEOUT).unwrap();
            meanwhile();
            drop(go);
            acting.join().unwrap()
        })
    }

    /// A listener whose replies the test reads itself, once it waits.
    #[track_caller]
    fn listener(&self, action: Action, id: &SessionId) -> Listener {
        let stream = self.connect();
        send(&stream, &guarded(action, id, &self.repo.main)).unwrap();
        assert_eq!(self.heard.cursor(), 0);
        Listener(io::BufReader::new(stream))
    }
}

/// A lab whose session has started, and the id it was given.
fn joined() -> (Lab, SessionId) {
    joined_with(|_| ())
}

fn joined_with(change: impl FnOnce(&mut TestService)) -> (Lab, SessionId) {
    let lab = Lab::with(Repo::new(), change);
    let (id, _) = lab.start(NAME, &lab.repo.main);
    lab.heard.connected();
    (lab, id)
}

struct Listener(io::BufReader<UnixStream>);

impl Listener {
    fn hears(&mut self) -> io::Result<Reply> {
        crate::read_reply(&mut self.0)
    }

    #[track_caller]
    fn hears_wake(&mut self, says: &str) {
        let wake = self.hears().unwrap();
        assert!(matches!(wake, Reply::Wake(text) if text.contains(says)));
    }

    // The daemon may have hung up already, which the next read tells.
    fn confirms(&self) {
        let _ = send(self.0.get_ref(), &Request::Printed);
    }

    #[track_caller]
    fn ends(&mut self) {
        let done = self.hears();
        assert!(matches!(done, Ok(Reply::Done)), "{:?}", done.err());
    }
}

/// A key's change, as the service hands it to a listener.
fn change(key: &str, position: u64) -> keys::Notice {
    keys::Notice {
        position,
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
    }
}

fn batch(position: u64, notice: keys::Notice) -> Batch {
    Batch {
        failures: vec![],
        position,
        keys: vec![notice],
    }
}

/// The key most tests watch.
const KEY: &str = "deploy/web";

/// A change to it, delivered at this position.
fn changed(position: u64) -> Batch {
    batch(position, change(KEY, position))
}

/// The request of `substate` with these words.
fn words(words: &[&str], dir: &Path) -> Request {
    command(Action::parse(words).unwrap(), NAME, dir)
}

/// The same for a watch whose keys go to a listener that already runs.
fn joining(line: &[&str], dir: &Path) -> Request {
    let mut request = words(line, dir);
    if let Request::Session { joins, .. } = &mut request {
        *joins = true;
    }
    request
}

/// A session that ended, and what a request it had made earlier hears now.
fn late(lab: &Lab, id: &SessionId) -> String {
    let request = guarded(Action::Read, id, &lab.repo.main);
    lab.send(request).unwrap()
}

#[test]
fn a_late_request_cannot_reopen_a_finished_session() {
    let (lab, id) = joined();
    lab.run(Action::End);
    assert!(late(&lab, &id).is_empty());
    assert!(lab.status().contains("active=0 waits=0"));
}

#[test]
fn a_late_request_cannot_follow_a_name_used_again() {
    let (lab, id) = joined();
    lab.run(Action::End);
    lab.start(NAME, &lab.repo.linked);
    assert!(late(&lab, &id).is_empty());
    assert!(lab.status().contains("active=1 waits=0"));
}

#[test]
fn losing_the_print_confirmation_does_not_repeat_a_listener() {
    let ((lab, _), (stream, peer)) = (joined(), UnixStream::pair().unwrap());
    let (home, listen) = (lab.home(), command(Action::Wait, NAME, &lab.repo.main));
    let mut replies = Replies::open(stream, listen, Some(&home)).unwrap();
    send(&peer, &Reply::Wake("ready".into())).unwrap();
    let Some(Reply::Wake(_)) = replies.next().unwrap() else {
        panic!("expected the wake")
    };
    // Drop the reply socket just after Printed, with the original
    // registration still available for an accidental second subscription.
    replies.printed().map(|()| drop(peer)).unwrap();
    assert!(replies.next().is_err());
    assert!(lab.status().contains("waits=0"));
}

#[test]
fn a_confirmation_arriving_after_a_slow_tick_is_not_dropped() {
    let (lab, id) = joined();
    let mut listener = lab.listener(Action::Wait, &id);
    lab.service.tells(&id, changed(7));
    // One slow tick finds the wake. The confirmation arrives during the next.
    lab.service.slow_tick(|| {});
    listener.hears_wake(KEY);
    lab.service.slow_tick(|| listener.confirms());
    listener.ends();
    assert_eq!(
        (lab.read().as_str(), lab.heard.cursors().last()),
        ("", Some(&7))
    );
}

#[test]
fn a_wake_sent_after_a_stall_still_has_its_time_to_confirm() {
    // Answered on the serving thread, the stall comes between the wait's
    // answer and the wake leaving.
    let (lab, id) = joined_with(|service| service.inline = true);
    let mut listener = lab.listener(Action::Wait, &id);
    // Saving before a wake leaves can stall past a listener's whole time
    // to confirm, as a full flush to disk on macOS can under load.
    lab.service.stall_wake.store(true, Ordering::Relaxed);
    lab.service.wakes(&id, changed(7));
    listener.hears_wake(KEY);
    // The daemon goes round again before the listener answers.
    lab.status();
    listener.confirms();
    listener.ends();
}

#[test]
fn a_slow_call_holds_up_only_its_own_session() {
    let (lab, _) = joined();
    let read = lab.holding(
        "wait",
        || lab.read(),
        || {
            // Another session starts, and so reports, meanwhile.
            lab.start("b", &lab.repo.linked);
        },
    );
    assert_eq!(read, "");
}

#[test]
fn a_start_outlasts_its_deadline_while_its_first_report_is_out() {
    let (lab, late) = (Lab::new(), REQUEST_TIMEOUT.as_secs() + 1);
    let started = lab.holding(
        "report",
        || lab.run(Action::Start),
        || {
            // The start's time runs out while the service answers, and the
            // daemon goes round meanwhile.
            lab.service.skew.fetch_add(late, Ordering::Relaxed);
            lab.status();
        },
    );
    assert_eq!(started, "");
}

#[test]
fn a_start_outlasts_the_daemons_own_work_on_it() {
    let (lab, _) = joined();
    let start = lab.connect();
    // The daemon has taken it in, and gets to it past its deadline.
    lab.status();
    lab.service.slow_tick(|| {
        let request = command(Action::Start, "b", &lab.repo.linked);
        send(&start, &request).unwrap();
    });
    let reply = crate::read_reply(&mut io::BufReader::new(start));
    assert!(matches!(reply, Ok(Reply::Done)));
}

#[test]
fn a_stop_waits_for_the_calls_out() {
    let (lab, _) = joined();
    let read = words(&["read", "test/stop"], &lab.repo.main);
    // Connected first, the daemon has taken it in before the command.
    let stop = lab.connect();
    // The stop waits to be read before the command's answer exists, and a
    // peer comes before an answer.
    let answer = lab.holding(
        "keys",
        || lab.send(read),
        || {
            send(&stop, &Request::Stop).unwrap();
        },
    );
    assert!(answer.is_ok());
    Listener(io::BufReader::new(stop)).ends();
}

/// A daemon that isn't served, with the session registered.
fn unserved(service: &TestService, dir: &Path, repo: &Repo) -> Daemon<'static, TestService> {
    let calls = Calls::new().unwrap();
    let mut daemon = Daemon {
        scenario: None,
        live: Live::default(),
        service: service.clone(),
        names: Names::new(calls.waker()),
        comments: Comments::default(),
        deploys: Deploys::default(),
        calls,
        state: State::load(&dir.join("live.json"), None, Duration::ZERO).unwrap(),
        path: None,
        trace: Trace::new(Mode::SubstateOnly, Duration::ZERO),
        added: false,
    };
    let (live, state) = (&mut daemon.live, &mut daemon.state);
    live.register(state, &Action::Start, &SessionId(NAME.into()), &repo.main)
        .unwrap();
    daemon
}

/// A client that waits for the session to start.
fn starting() -> Peer {
    let (stream, _client) = UnixStream::pair().unwrap();
    let mut peer = Peer::new(stream, 1, Duration::ZERO).unwrap();
    peer.subscription = Some(Subscription {
        id: SessionId(NAME.into()),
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
    peer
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

/// Has the daemon wait for the session on a thread of its own, which the
/// service doesn't answer while this is held.
fn waits_out(daemon: &mut Daemon<'_, TestService>) -> mpsc::Sender<()> {
    let (started, go) = daemon.service.hold("wait");
    let session = &daemon.state.sessions[&SessionId(NAME.into())];
    let actor = session.binding.as_ref().unwrap().actor.clone();
    let wait = |service: &mut dyn Service, actor: &Registration| service.wait(actor, 0);
    let answer = |batch| Answer::Peer(1, ForPeer::Batch(woken(batch)));
    let calls = &mut daemon.calls;
    let answered = calls.start(&mut daemon.service, &actor, wait, answer);
    assert!(answered.is_none());
    started.recv_timeout(REQUEST_TIMEOUT).unwrap();
    go
}

#[test]
fn a_peer_sets_no_deadline_while_the_service_answers_for_it() {
    let ((service, _heard), dir) = (TestService::new(), tempfile::tempdir().unwrap());
    let mut daemon = unserved(&service, dir.path(), &Repo::new());
    let (peers, late) = ([starting()], REQUEST_TIMEOUT * 2);
    let before = daemon.deadline(&peers, late, None, None);
    let _held = waits_out(&mut daemon);
    // Its passed deadline would otherwise wake the daemon at once, again.
    let after = daemon.deadline(&peers, late, None, None);
    assert_eq!((before, after), (Some(REQUEST_TIMEOUT), None));
}

#[test]
fn a_disconnected_terminal_cannot_follow_a_reused_name() {
    let (mut lab, _) = joined();
    let (home, listen) = (lab.home(), command(Action::Wait, NAME, &lab.repo.main));
    let mut replies = Replies::open(lab.connect(), listen, Some(&home)).unwrap();
    lab.heard.cursor();
    lab.restart();
    // Let retirement and reuse win the race with the old listener's next read.
    let _ = [Action::End, Action::Start].map(|action| lab.run(action));
    assert!(replies.next().is_err());
    assert!(lab.status().contains("active=1 waits=0"));
}

#[test]
fn a_session_is_unknown_until_it_starts() {
    let lab = Lab::new();
    let read = lab.session(Action::Read, NAME, &lab.repo.main);
    assert!(read.is_err());
}

#[test]
fn a_session_starts_from_any_folder_under_an_id_of_its_own() {
    let lab = Lab::new();
    let (id, work) = lab.start(NAME, &lab.repo.main.join("src"));
    assert_eq!(work.base, lab.repo.base);
    assert_ne!(id.0, NAME);
}

#[test]
fn a_session_stays_in_its_worktree_and_a_daemon_in_its_repository() {
    let (lab, _) = joined();
    let elsewhere = lab.session(Action::Read, NAME, &lab.repo.linked);
    let other = lab.session(Action::Start, "other", &Repo::new().main);
    assert!(elsewhere.is_err() && other.is_err());
}

#[test]
fn a_session_in_a_linked_worktree_is_another_and_only_it_ends() {
    let (lab, id) = joined();
    let (linked, _) = lab.start("linked", &lab.repo.linked);
    lab.session(Action::End, "linked", &lab.repo.linked)
        .unwrap();
    assert_ne!(id, linked);
    assert_eq!(*lab.service.calls(), [(linked, keys::Operation::End)]);
    assert!(lab.heard.no_report());
}

/// A session told that another is ahead of it on the line it edited.
fn behind() -> (Lab, SessionId, WorkingSet) {
    let (lab, id) = joined();
    edit(&lab.repo, "two", "edited");
    let (_, work) = lab.heard.next();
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
    let told = Batch::told(NAME, 2, vec![Told::Advice(signal)]);
    lab.service.tells(&id, told);
    (lab, id, work)
}

/// An adapter's word that it queued a reminder of what is unread, or this.
fn reminder(position: u64, event: Event) -> Request {
    Request::Reminder {
        id: SessionId(NAME.into()),
        position,
        event,
    }
}

#[test]
fn unread_advice_wakes_the_next_listener() {
    let (lab, ..) = behind();
    assert!(lab.run(Action::Wait).contains("ahead of you in line"));
}

#[test]
fn what_followed_advice_is_noted() {
    for (from, event) in [("two", Event::EditedAgain), ("five", Event::Moved)] {
        let (lab, ..) = behind();
        lab.read();
        edit(&lab.repo, from, "edited again");
        lab.heard.next();
        assert_eq!(lab.noted(event, 2), 1, "{event:?}");
    }
}

#[test]
fn diagnostics_name_no_session_file_or_report() {
    let (lab, id, work) = behind();
    lab.send(reminder(2, Event::Queued)).unwrap();
    lab.read();
    let log = lab.diagnostics();
    lab.keeps_private(&[NAME, FILE, &id.0, &work.report.0]);
    assert!(log.iter().all(|d| d.mode == Mode::Fixture));
    assert_eq!(lab.noted(Event::Queued, 2), 1);
}

#[test]
fn an_edit_made_while_the_daemon_was_down_is_reported_as_it_returns() {
    let (mut lab, id) = joined();
    lab.stop();
    edit(&lab.repo, "seven", "offline");
    lab.serve();
    let (same, work) = lab.heard.next();
    assert_eq!(id, same);
    assert_eq!(work.files[FILE].as_ref().unwrap()[0].start.get(), 7);
    assert_eq!(lab.read(), "");
}

/// The service goes as the session reads, and returns.
fn outage(lab: &Lab) {
    lab.service.offline.store(true, Ordering::Relaxed);
    let read = lab.session(Action::Read, NAME, &lab.repo.main);
    lab.service.offline.store(false, Ordering::Relaxed);
    assert!(read.is_err());
}

#[test]
fn a_service_that_returns_is_sent_the_same_work_as_a_new_report() {
    let lab = Lab::new();
    let (id, before) = lab.start(NAME, &lab.repo.main);
    outage(&lab);
    let (same, rescan) = lab.heard.next();
    assert_eq!((same, rescan.files), (id, before.files));
    assert_ne!(rescan.report, before.report);
}

#[test]
fn an_outage_and_its_end_are_noted() {
    let (lab, _) = joined();
    outage(&lab);
    lab.heard.next();
    let log: Vec<_> = lab.diagnostics().iter().map(|d| d.event).collect();
    for event in [Event::Disconnected, Event::Reconnected, Event::Rescan] {
        assert!(log.contains(&event), "missing {event:?}");
    }
}

#[test]
fn a_name_started_again_after_its_end_is_another_session() {
    let (lab, id) = joined();
    lab.run(Action::End);
    let (next, _) = lab.start(NAME, &lab.repo.main);
    assert_eq!(*lab.service.calls(), [(id.clone(), keys::Operation::End)]);
    assert_ne!(next, id);
}

/// One session's observation, run by hand.
struct Observed {
    live: Live,
    state: State,
    service: TestService,
    calls: Calls,
    trace: Trace,
    heard: Heard,
    id: SessionId,
    _repo: Repo,
    _dir: tempfile::TempDir,
}

impl Observed {
    /// Its first report has gone.
    fn new() -> Self {
        let (mut service, heard) = TestService::new();
        service.inline = true;
        let (repo, dir) = (Repo::new(), tempfile::tempdir().unwrap());
        let state = State::load(&dir.path().join("live.json"), None, Duration::ZERO);
        let mut observed = Self {
            live: Live::default(),
            state: state.unwrap(),
            service,
            calls: Calls::new().unwrap(),
            trace: Trace::new(Mode::SubstateOnly, Duration::ZERO),
            heard,
            id: SessionId("agent".into()),
            _repo: repo,
            _dir: dir,
        };
        let (live, state) = (&mut observed.live, &mut observed.state);
        live.register(state, &Action::Start, &observed.id, &observed._repo.main)
            .unwrap();
        state.register(&observed.id).seen = Some(Duration::ZERO);
        let mut fds = [PollFd::new(live.observers().next().unwrap(), PollFlags::IN)];
        let timeout = Timespec::try_from(Duration::from_secs(5)).unwrap();
        assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
        observed.tick(Duration::ZERO);
        observed.heard.next();
        observed
    }

    fn tick(&mut self, now: Duration) {
        let mut calls = Asker {
            service: &mut self.service,
            calls: &mut self.calls,
        };
        let (state, trace) = (&mut self.state, &mut self.trace);
        self.live.tick(state, &mut calls, trace, now);
    }

    fn away_at(&self) -> Duration {
        self.state.sessions[&self.id].away_at().unwrap()
    }
}

#[test]
fn an_idle_session_sets_only_the_deadline_at_which_it_is_away() {
    let idle = Observed::new();
    let deadline = idle.live.deadline(&idle.state, Duration::ZERO);
    assert_eq!(deadline, Some(idle.away_at()));
}

#[test]
fn an_idle_session_makes_no_calls_and_is_not_observed_once_away() {
    let mut idle = Observed::new();
    let away = idle.away_at();
    for now in [away / 2, away, away * 2] {
        idle.tick(now);
    }
    let exit = idle.state.until_exit(away);
    assert!(idle.service.calls().is_empty() && idle.heard.no_report());
    assert_eq!(idle.service.waits(), 0);
    assert_eq!(idle.live.observers().count(), 0);
    assert_eq!(exit, Some(substate_client::IDLE_TIMEOUT));
}

/// GitHub's word on a commit.
fn notice(kind: Kind, position: u64, head: &str) -> Notice {
    Notice {
        position,
        kind,
        head: head.into(),
        branch: "private-branch".into(),
        path: Some(FILE.into()),
        lines: None,
    }
}

#[test]
fn a_landing_is_told_unless_the_sessions_history_has_it() {
    let (lab, id) = joined();
    let told = |position, head: &str| {
        let landed = Told::GitHub(notice(Kind::Landed, position, head));
        lab.service
            .tells(&id, Batch::told(NAME, position, vec![landed]));
        lab.read()
    };
    let (held, new) = (told(2, &lab.repo.base), told(3, &"f".repeat(40)));
    assert_eq!(held, "");
    assert!(new.contains("fffffff landed on private-branch"), "{new}");
}

const HEAD: &str = "fedcba98765";

#[test]
fn a_note_alone_waits_for_a_wake() {
    let (lab, id) = joined();
    let note = Told::GitHub(notice(Kind::Green, 2, HEAD));
    lab.service.tells(&id, Batch::told(NAME, 2, vec![note]));
    assert_eq!(lab.read(), "");
}

/// A session with a landing and a note unread, and a reminder of them.
fn noticed() -> Lab {
    let (lab, id) = joined();
    let told = [(Kind::Green, 2), (Kind::Landed, 3)];
    let told = told.map(|(kind, position)| Told::GitHub(notice(kind, position, HEAD)));
    lab.service.tells(&id, Batch::told(NAME, 5, told.into()));
    lab.send(reminder(5, Event::Queued)).unwrap();
    lab
}

/// The same after a read whose output could not be written.
fn unprinted() -> Lab {
    let lab = noticed();
    let read = command(Action::Read, NAME, &lab.repo.main);
    let failed = exchange(lab.connect(), read, &mut [][..]).unwrap_err();
    assert_eq!(failed.kind(), io::ErrorKind::WriteZero);
    lab
}

#[test]
fn an_adapter_can_only_describe_its_own_reminder() {
    let forged = reminder(5, Event::Acknowledged);
    assert!(noticed().send(forged).is_err());
}

#[test]
fn a_notice_that_was_not_printed_is_not_acknowledged() {
    let lab = unprinted();
    let log = lab.diagnostics();
    lab.keeps_private(&[NAME, FILE, "private-branch", &HEAD[..7]]);
    assert!(
        !log.iter()
            .any(|d| matches!(d.event, Event::Printed | Event::Acknowledged))
    );
}

#[test]
fn a_notice_that_was_not_printed_is_replayed_once_with_its_notes_last() {
    let lab = unprinted();
    let output = lab.run(Action::Wait);
    assert!(output.starts_with("Replaying an unconfirmed wake.\n"));
    assert!(output.contains("fedcba9 landed on private-branch"));
    assert!(output.contains(FILE));
    assert!(output.lines().last().unwrap().contains("green again"));
    assert_eq!(lab.read(), "");
}

#[test]
fn each_step_of_a_delivery_is_noted_once() {
    let lab = unprinted();
    lab.run(Action::Wait);
    for (event, position) in [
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
        assert_eq!(lab.noted(event, position), 1, "{event:?} {position}");
    }
}

const DEPLOY_COMMIT: &str = "2170fde123456789012345678901234567890abc";

/// A key that a service set, at version 2.
fn stored(key: &str) -> keys::Record {
    keys::Record {
        key: key.into(),
        value: None,
        status: "ready".into(),
        commit: Some(DEPLOY_COMMIT.into()),
        version: 2,
        position: 9,
        link: Some("https://example.test".into()),
        detail: Some("deployed".into()),
        source: keys::Source {
            kind: keys::Writer::Service,
            id: "service".into(),
            at: 123,
        },
        expires_at: None,
    }
}

/// A session where the store holds this key.
fn holding(key: &str) -> (Lab, SessionId) {
    let (lab, id) = joined();
    *lab.service.record.lock().unwrap() = Some(stored(key));
    (lab, id)
}

/// What `substate` prints for these words.
fn says(lab: &Lab, line: &[&str]) -> io::Result<String> {
    lab.send(words(line, &lab.repo.main))
}

#[test]
fn a_listed_key_shows_its_status_version_and_short_commit() {
    let (lab, _) = holding(KEY);
    let status = says(&lab, &["keys"]).unwrap();
    assert!(status.contains(KEY) && !status.contains("GitHub"));
    assert!(status.contains("ready at 2170fde") && !status.contains(DEPLOY_COMMIT));
    assert!(status.contains("version=2"));
}

#[test]
fn a_key_that_is_read_shows_its_whole_commit() {
    let (lab, _) = holding(KEY);
    let detail = says(&lab, &["read", KEY]).unwrap();
    assert!(detail.contains(&format!("commit={DEPLOY_COMMIT}")));
    assert!(!detail.contains("GitHub"));
}

#[test]
fn a_set_at_an_old_version_says_that_it_conflicts() {
    let (lab, _) = holding(KEY);
    let failed = says(&lab, &["set", KEY, "ready", "--if-version", "42"]);
    assert_eq!(failed.unwrap_err().to_string(), "version conflict");
}

#[test]
fn a_set_carries_its_commit_and_version_and_shows_what_is_held() {
    let (lab, _) = holding(KEY);
    let flags = ["--if-version", "1", "--commit", DEPLOY_COMMIT];
    let line = says(&lab, &[&["set", KEY, "ready"], &flags[..]].concat()).unwrap();
    let calls = lab.service.calls();
    let Some((
        _,
        keys::Operation::Set {
            commit, if_version, ..
        },
    )) = calls.last()
    else {
        panic!("{calls:?}")
    };
    assert_eq!(
        (commit.as_deref(), *if_version),
        (Some(DEPLOY_COMMIT), Some(1))
    );
    assert!(line.contains("detail=deployed") && line.contains("https://example.test"));
}

/// A listener for two keys, one of which it read, and what woke it.
fn watched() -> (Lab, SessionId, String) {
    let (lab, id) = holding(KEY);
    says(&lab, &["read", KEY]).unwrap();
    let listen = words(&["watch", KEY, "test/build"], &lab.repo.main);
    let output = lab.woken(listen, || lab.service.wakes(&id, batch(10, change(KEY, 8))));
    (lab, id, output)
}

#[test]
fn a_watch_of_keys_subscribes_once_and_says_what_changed() {
    let (lab, id, output) = watched();
    let expected = watch(&[KEY, "test/build"]).having_read(KEY, 2);
    assert_eq!(lab.service.subscriptions(), [(id, expected)]);
    assert!(output.contains(KEY) && output.contains("ready"), "{output}");
}

#[test]
fn a_watched_key_is_delivered_and_noted_like_any_advice() {
    let (lab, ..) = watched();
    lab.keeps_private(&[KEY, DEPLOY_COMMIT]);
    assert_eq!(lab.noted(Event::Printed, 8), 1);
    assert_eq!(lab.noted(Event::Acknowledged, 10), 1);
}

#[test]
fn a_watch_names_the_versions_the_session_read() {
    let (lab, id) = joined();
    for key in [KEY, "test/login"] {
        *lab.service.record.lock().unwrap() = Some(stored(key));
        says(&lab, &["read", key]).unwrap();
    }
    lab.service.tells(&id, changed(8));
    // Only the keys it watches: the service need not know the rest.
    says(&lab, &["watch", "deploy/*"]).unwrap();
    let expected = watch(&["deploy/*"]).having_read(KEY, 2);
    assert_eq!(lab.service.subscriptions(), [(id, expected)]);
}

#[test]
fn a_named_key_joins_the_running_listener_which_hears_what_it_holds() {
    let ((lab, id), mut said) = (joined(), String::new());
    let main = &lab.repo.main;
    let woken = lab.woken(joining(&["watch"], main), || {
        // No event from the service says that the key holds something, and
        // the listener reads nothing while this call is out: a read still
        // under way would end it before the key joins.
        let add = || lab.send(joining(&["watch", KEY], main)).unwrap();
        said = lab.holding("keys", add, || lab.service.tells(&id, changed(8)));
    });
    assert!(
        said.contains(&format!("already running for {NAME}")),
        "{said}"
    );
    assert!(woken.contains(KEY) && woken.contains("ready"), "{woken}");
    assert!(lab.status().contains("waits=0 "));
}

/// The same command, saying what the session is doing.
#[track_caller]
fn doing(lab: &Lab, line: &[&str], text: &str) {
    self::line(lab, line, text, false);
}

/// The same command, saying a line, and whether it is what the session needs
/// from its person.
#[track_caller]
fn line(lab: &Lab, line: &[&str], text: &str, needs_you: bool) {
    let mut request = words(line, &lab.repo.main);
    if let Request::Session { said, .. } = &mut request {
        let text = text.into();
        said.says(Some(crate::live::Line { text, needs_you }));
    }
    lab.send(request).unwrap();
}

/// Waits for a report that says this, and that it is old or isn't.
#[track_caller]
fn reported(lab: &Lab, text: &str, past: bool) {
    let says = |work: WorkingSet| work.doing.is_some_and(|d| d.text == text && d.past == past);
    while !says(lab.heard.next().1) {}
}

/// What a command would say of an old line.
fn old_line(lab: &Lab) -> Option<String> {
    let status = lab.send(Request::WatchStatus(SessionId(NAME.into())));
    let status: crate::listener::Status = serde_json::from_str(&status.unwrap()).unwrap();
    status.old_line
}

#[test]
fn what_a_session_is_doing_is_reported_as_it_says_it() {
    let (lab, _) = joined();
    doing(&lab, &["start"], "Fix the test");
    reported(&lab, "Fix the test", false);
    assert_eq!(old_line(&lab), None);
}

#[test]
fn a_wake_makes_what_a_session_is_doing_old() {
    let (lab, id) = joined();
    lab.service.tells(&id, changed(8));
    doing(&lab, &["watch", KEY], "Wait for web");
    reported(&lab, "Wait for web", true);
    assert_eq!(old_line(&lab).as_deref(), Some("Wait for web"));
}

#[test]
fn a_wake_answers_nothing_that_a_session_needs_from_its_person() {
    let (lab, id) = joined();
    lab.service.tells(&id, changed(8));
    line(&lab, &["watch", KEY], "Choose a colour", true);
    assert_eq!(old_line(&lab), None);
    doing(&lab, &["start"], "Paint it");
    reported(&lab, "Paint it", false);
}

#[test]
fn a_line_that_comes_right_after_a_switch_is_of_the_new_branch() {
    let (lab, _) = joined();
    worktrees::git(&lab.repo.main, &["switch", "-qc", "next"]);
    doing(&lab, &["start"], "Begin the next");
    reported(&lab, "Begin the next", false);
}

#[test]
fn a_new_branch_makes_what_a_session_is_doing_old() {
    let (lab, _) = joined();
    doing(&lab, &["start"], "Fix the test");
    worktrees::git(&lab.repo.main, &["switch", "-qc", "next"]);
    reported(&lab, "Fix the test", true);
}

/// What a listener that runs prints when this one starts, which then runs in
/// its place until the session ends.
fn taken_over(lab: &Lab, older: Request, newer: Request) -> String {
    thread::scope(|scope| {
        let older = scope.spawn(|| lab.send(older).unwrap());
        lab.until("waits=1 ");
        scope.spawn(|| lab.send(newer));
        let said = older.join().unwrap();
        lab.until("waits=1 ");
        lab.run(Action::End);
        said
    })
}

#[test]
fn a_named_key_takes_over_for_a_program_that_needs_the_wakes() {
    let (lab, _) = joined();
    // With no listener to join, a named watch is the listener.
    let older = joining(&["watch", "test/build"], &lab.repo.main);
    let newer = words(&["watch", "test/lint"], &lab.repo.main);
    assert_eq!(taken_over(&lab, older, newer), "");
}

/// The registration of the session in this folder, if that is its worktree.
fn lookup(lab: &Lab, dir: &Path) -> io::Result<String> {
    lab.send(Request::Registration {
        id: SessionId(NAME.into()),
        checkout: substate_observation::discover(dir).unwrap(),
    })
}

/// The one session in this folder, if there is one.
fn only(lab: &Lab, dir: &Path) -> String {
    let checkout = substate_observation::discover(dir).unwrap();
    lab.send(Request::OnlySession { checkout }).unwrap()
}

#[test]
fn a_registration_is_found_only_from_its_own_worktree() {
    let (lab, id) = joined();
    let found = lookup(&lab, &lab.repo.main.join("src")).unwrap();
    assert_eq!(found, id.0);
    assert!(lookup(&lab, &lab.repo.linked).is_err());
    assert_eq!(only(&lab, &lab.repo.main), id.0);
    assert_eq!(only(&lab, &lab.repo.linked), "");
}

#[test]
fn a_registration_is_found_only_while_its_session_lasts() {
    let lab = Lab::new();
    let before = lookup(&lab, &lab.repo.main);
    lab.start(NAME, &lab.repo.main);
    lab.run(Action::End);
    let after = lookup(&lab, &lab.repo.main);
    assert!(before.is_err() && after.is_err());
}

#[test]
fn a_name_started_again_has_another_registration() {
    let (lab, id) = joined();
    let _ = [Action::End, Action::Start].map(|action| lab.run(action));
    assert_ne!(lookup(&lab, &lab.repo.main).unwrap(), id.0);
}

/// What the daemon saved, how often it asked and what it was asked to do.
/// A start replies before the daemon finishes saving its last-seen time, so
/// this waits for that turn to finish.
fn trail(lab: &Lab) -> (Vec<u8>, usize, usize) {
    lab.status();
    let saved = fs::read(lab.home().checkpoint(false)).unwrap();
    (saved, lab.service.waits(), lab.service.calls().len())
}

#[test]
fn a_lookup_changes_and_asks_nothing() {
    let (lab, _) = joined();
    let before = trail(&lab);
    lookup(&lab, &lab.repo.main).unwrap();
    only(&lab, &lab.repo.main);
    assert!(trail(&lab) == before);
}

/// Saved state paired with this repository, and where it is saved.
fn pairing(repo: &Repo) -> (State, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.json");
    let mut state = State::load(&path, None, Duration::ZERO).unwrap();
    state.bind_repository(Some(&repository(repo))).unwrap();
    (state, path, dir)
}

fn repository(repo: &Repo) -> substate_protocol::RepositoryId {
    substate_observation::discover(&repo.main).unwrap().1
}

fn register(state: &mut State, action: Action, root: &Path) -> Result<(), &'static str> {
    let id = SessionId(NAME.into());
    Live::default()
        .register(state, &action, &id, root)
        .map(drop)
}

#[test]
fn a_pairing_takes_no_session_unstarted_or_from_another_repository() {
    let (repo, other) = (Repo::new(), Repo::new());
    let (mut state, ..) = pairing(&repo);
    assert!(register(&mut state, Action::Read, &repo.main).is_err());
    assert!(register(&mut state, Action::Start, &other.main).is_err());
    assert!(state.sessions.is_empty());
}

#[test]
fn a_pairing_covers_every_linked_worktree() {
    let repo = Repo::new();
    let (mut state, ..) = pairing(&repo);
    register(&mut state, Action::Start, &repo.linked).unwrap();
    assert_eq!(state.scope.unwrap().repository, repository(&repo));
}

/// What a daemon recovers of a session in the linked worktree.
fn recovered(repo: &Repo) -> State {
    let (mut state, path, _dir) = pairing(repo);
    register(&mut state, Action::Start, &repo.linked).unwrap();
    state.save(&path).unwrap();
    State::load(&path, None, Duration::ZERO).unwrap()
}

#[test]
fn recovered_sessions_are_only_for_the_repository_they_were_in() {
    let (repo, other) = (Repo::new(), Repo::new());
    let mut state = recovered(&repo);
    assert!(state.bind_repository(Some(&repository(&other))).is_err());
    assert!(state.bind_repository(Some(&repository(&repo))).is_ok());
    assert!(register(&mut state, Action::Read, &repo.linked).is_ok());
}

/// One whose pairing the service refused as a session waited.
fn refused() -> (Lab, io::Error) {
    let (lab, _) = joined_with(|service| service.reject_wait = true);
    lab.start("linked", &lab.repo.linked);
    let wait = lab.session(Action::Wait, NAME, &lab.repo.main);
    (lab, wait.unwrap_err())
}

#[test]
fn a_refused_pairing_ends_the_wait_and_the_daemon() {
    let (mut lab, error) = refused();
    lab.stop();
    assert_eq!(error.to_string(), PAIRING_DENIED);
    assert_eq!(lab.service.waits(), 1);
    assert!(lab.home().connect().unwrap().is_none());
}

#[test]
fn a_refused_pairings_sessions_do_not_return_with_the_next_daemon() {
    let (mut lab, _) = refused();
    lab.service.reject_wait = false;
    lab.restart();
    assert!(lab.status().contains("active=0 waits=0"));
}

/// Two sessions that started and ended, the first started twice.
fn came_and_went() -> (Lab, SessionId, SessionId) {
    let (lab, a) = joined();
    let (b, _) = lab.start("second", &lab.repo.linked);
    lab.run(Action::Start);
    lab.run(Action::End);
    lab.session(Action::End, "second", &lab.repo.linked)
        .unwrap();
    lab.status();
    (lab, a, b)
}

#[test]
fn one_stream_follows_every_session_and_opens_again_only_as_they_change() {
    let (lab, a, b) = came_and_went();
    let streams = lab.service.streams.lock().unwrap();
    assert_eq!(*streams, [vec![a.clone()], vec![a, b.clone()], vec![b]]);
    assert_eq!(lab.service.waits(), 0);
}

#[test]
fn the_stream_closes_with_the_last_session() {
    let (lab, ..) = came_and_went();
    let mut socket = lab.service.sender.lock().unwrap().take().unwrap();
    assert_eq!(socket.read(&mut [0]).unwrap(), 0);
}

/// A session that was told of a change at this position.
fn confirmed(position: u64) -> (Lab, SessionId) {
    let (lab, id) = joined();
    lab.service.tells(&id, changed(position));
    lab.read();
    assert_eq!(lab.heard.cursor(), 0);
    (lab, id)
}

#[test]
fn a_wait_reads_on_from_the_position_the_session_confirmed() {
    let (lab, id) = confirmed(4);
    let woken = lab.wakes_to(|| {
        lab.service.invalidate();
        assert_eq!([lab.heard.cursor(), lab.heard.cursor()], [4, 4]);
        lab.service.wakes(&id, changed(9));
    });
    let after = lab.read();
    assert!(woken.contains(KEY) && after.is_empty());
    assert_eq!(lab.heard.cursors(), [4, 9]);
}

#[test]
fn a_reconnected_wait_reads_again_only_when_the_service_is_ready() {
    let (lab, id) = confirmed(4);
    let woken = lab.wakes_to(|| {
        assert_eq!(lab.heard.cursor(), 4);
        lab.service.sender.lock().unwrap().take();
        lab.heard.connected();
        lab.status();
        assert!(lab.heard.cursors().is_empty());
        lab.service.wakes(&id, changed(9));
    });
    assert!(woken.contains(KEY));
    assert_eq!(lab.heard.cursors(), [4]);
}

/// A session whose registration the service forgot, and its reports before
/// and after.
fn expired() -> (Lab, [(SessionId, WorkingSet); 2]) {
    let lab = Lab::new();
    let before = lab.start(NAME, &lab.repo.main);
    lab.heard.connected();
    lab.service.expire();
    lab.heard.connected();
    assert!(!lab.service.streams.lock().unwrap().is_empty());
    let after = lab.heard.reports.lock().unwrap().try_recv();
    (lab, [before, after.expect("reported before retry")])
}

#[test]
fn an_expired_session_reports_the_same_work_anew() {
    let (_, [(id, before), (same, after)]) = expired();
    assert_eq!((id, before.files), (same, after.files));
    assert_ne!(before.report, after.report);
}

#[test]
fn an_expired_session_is_followed_again_without_a_wait() {
    let (lab, [(id, _), _]) = expired();
    let streams = lab.service.streams.lock().unwrap();
    assert_eq!(*streams, [vec![id.clone()], vec![id]]);
    assert_eq!(lab.service.waits(), 0);
}

#[test]
fn a_waiting_watch_subscribes_again_only_once_it_expired() {
    for expires in [false, true] {
        let (lab, id) = joined();
        let listen = words(&["watch", KEY, "test/build"], &lab.repo.main);
        let text = lab.woken(listen, || {
            assert_eq!(lab.heard.cursor(), 0);
            if expires {
                lab.service.expire();
            } else {
                lab.service.invalidate();
            }
            // The subscription goes back on a call thread, and the wait
            // follows its answer: only then has the service heard it.
            assert_eq!(lab.heard.cursor(), 0);
            lab.service.wakes(&id, changed(8));
        });
        let once = (id, watch(&[KEY, "test/build"]));
        let sent = if expires { vec![once; 2] } else { vec![once] };
        assert_eq!(lab.service.subscriptions(), sent);
        assert_eq!(text.matches(KEY).count(), 1);
    }
}

fn repo_with_origin() -> Repo {
    let repo = Repo::new();
    let git = |args: &[&str]| worktrees::git(&repo.main, args);
    let url = "https://github.com/TestOrg/Example.git";
    git(&["remote", "add", "origin", url]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["remote", "set-head", "origin", "main"]);
    repo
}

/// Starts the session here with these flags.
fn labelled(lab: &Lab, dir: &Path, flags: &[&str]) -> io::Result<String> {
    let line = [&["start", "--session", NAME][..], flags].concat();
    let (action, id) = crate::args::session(&line)?;
    lab.session(action, &id.0, dir)
}

const FORK: &str = "https://private-user@example.invalid/private-repo";

/// A repository with two remotes, neither of them fetched or chosen.
fn unfetched() -> Lab {
    let lab = Lab::new();
    let (main, linked) = (lab.repo.main.to_str().unwrap(), &lab.repo.linked);
    worktrees::git(linked, &["remote", "add", "origin", main]);
    worktrees::git(linked, &["remote", "add", "private-fork", FORK]);
    lab
}

fn choose_origin(lab: &Lab) {
    let choice = ["config", "--local", "substate.remote", "origin"];
    worktrees::git(&lab.repo.linked, &choice);
}

fn fetch_origin(lab: &Lab) {
    choose_origin(lab);
    worktrees::git(&lab.repo.linked, &["fetch", "origin"]);
    let head = ["remote", "set-head", "origin", "--auto"];
    worktrees::git(&lab.repo.linked, &head);
}

/// Fails unless a start says how to go on, with nothing private in that or
/// in what is noted, and nothing sent or saved.
#[track_caller]
fn stays_local(lab: &Lab, says: &[&str]) {
    let flags = ["--title", "private-title"];
    let error = labelled(lab, &lab.repo.linked, &flags).unwrap_err();
    let error = error.to_string();
    let main = lab.repo.main.to_str().unwrap();
    assert!(says.iter().all(|text| error.contains(text)), "{error}");
    assert!(!error.contains("private-") && !error.contains(main));
    lab.keeps_private(&["private-", main]);
    assert!(lab.heard.no_report());
    assert!(!lab.home().checkpoint(false).exists());
}

#[test]
fn a_choice_of_remotes_is_asked_for() {
    stays_local(&unfetched(), &["git remote", "substate.remote"]);
}

#[test]
fn a_remote_without_its_default_branch_is_to_be_fetched() {
    let lab = unfetched();
    choose_origin(&lab);
    stays_local(
        &lab,
        &["git fetch origin", "git remote set-head origin --auto"],
    );
}

#[test]
fn a_start_that_failed_works_once_the_remote_is_set_up() {
    let (lab, title) = (unfetched(), ["--title", "private-title"]);
    let failed = labelled(&lab, &lab.repo.linked, &title);
    fetch_origin(&lab);
    let started = labelled(&lab, &lab.repo.linked, &title);
    let work = lab.heard.next().1;
    assert!(failed.is_err() && started.is_ok());
    assert_eq!(
        (&work.base, work.task_title.as_deref()),
        (&lab.repo.base, Some(title[1]))
    );
}

/// A linked worktree on a branch that shares no history, after each of
/// these commands: in the linked worktree, or in the main one.
fn orphan(then: &[(bool, &[&str])]) -> Lab {
    let lab = Lab::new();
    worktrees::git(&lab.repo.linked, &["switch", "--orphan", "new"]);
    for (linked, args) in then {
        let dir = if *linked {
            &lab.repo.linked
        } else {
            &lab.repo.main
        };
        worktrees::git(dir, args);
    }
    lab
}

const ROOT: (bool, &[&str]) = (true, &["commit", "--allow-empty", "-m", "root"]);
const RENAMED: (bool, &[&str]) = (false, &["branch", "-m", "old-main"]);

#[test]
fn local_setup_errors_say_which_commit_branch_or_history_is_missing() {
    for (then, says) in [
        (&[][..], "first commit"),
        (&[ROOT], "no common ancestor"),
        (&[ROOT, RENAMED], "git branch main BASE"),
    ] {
        let lab = orphan(then);
        let error = lab.session(Action::Start, NAME, &lab.repo.linked);
        let error = error.unwrap_err().to_string();
        assert!(error.contains(says), "{error}");
        assert!(lab.heard.no_report());
    }
}

#[test]
fn a_base_branch_made_as_told_is_the_sessions_base() {
    let lab = orphan(&[ROOT, RENAMED, (true, &["branch", "main", "HEAD"])]);
    let (_, work) = lab.start(NAME, &lab.repo.linked);
    let head = worktrees::git(&lab.repo.linked, &["rev-parse", "HEAD"]);
    assert_eq!(work.base, head);
}

const UNSUPPORTED: &str = "tracked-private\tfile";

/// Tracks a file in the linked worktree whose name can't be reported.
fn stage_unsupported_path(lab: &Lab) {
    let file = lab.repo.linked.join(UNSUPPORTED);
    fs::write(file, "private contents").unwrap();
    worktrees::git(&lab.repo.linked, &["add", UNSUPPORTED]);
}

fn rename_it(lab: &Lab) {
    worktrees::git(&lab.repo.linked, &["mv", UNSUPPORTED, "valid"]);
}

/// One whose first snapshot was refused, and what was said of it.
fn unsupported() -> (Lab, String) {
    let lab = Lab::new();
    stage_unsupported_path(&lab);
    let error = lab.session(Action::Start, NAME, &lab.repo.linked);
    (lab, error.unwrap_err().to_string())
}

#[test]
fn a_refused_first_snapshot_leaves_no_session_and_names_nothing_private() {
    let (lab, error) = unsupported();
    assert!(error.contains("git status") && !error.contains("private"));
    assert!(lab.status().contains("active=0"));
    assert!(lab.heard.no_report());
}

#[test]
fn a_refused_session_is_to_be_started_again() {
    let (lab, _) = unsupported();
    rename_it(&lab);
    let read = lab.session(Action::Read, NAME, &lab.repo.linked);
    let (_, work) = lab.start(NAME, &lab.repo.linked);
    assert!(read.unwrap_err().to_string().contains("substate start"));
    assert!(work.files.contains_key("valid"));
}

/// A session whose worktree could no longer be reported as its daemon
/// restarted.
fn broken_after_restart() -> (Lab, SessionId) {
    let mut lab = Lab::new();
    let (id, _) = lab.start("existing", &lab.repo.linked);
    lab.stop();
    stage_unsupported_path(&lab);
    lab.serve();
    (lab, id)
}

#[test]
fn a_broken_scan_after_restart_rejects_only_new_registrations() {
    let (lab, _) = broken_after_restart();
    let new = lab.session(Action::Start, "new", &lab.repo.linked);
    assert!(new.unwrap_err().to_string().contains("git status"));
    assert!(lab.status().contains("active=1"));
}

#[test]
fn a_session_reports_again_once_its_worktree_is_mended() {
    let (lab, id) = broken_after_restart();
    rename_it(&lab);
    let (same, work) = lab.heard.next();
    assert_eq!(id, same);
    assert!(work.files.contains_key("valid"));
}

/// A session where the remote names the repository, started with these flags,
/// and what it reported.
fn titled(flags: &[&str]) -> (Lab, SessionId, WorkingSet) {
    let lab = Lab::with(repo_with_origin(), |_| ());
    labelled(&lab, &lab.repo.main, flags).unwrap();
    let (id, work) = lab.heard.next();
    (lab, id, work)
}

fn labels(work: &WorkingSet) -> [Option<&str>; 2] {
    [&work.task_title, &work.repository_name].map(Option::as_deref)
}

#[test]
fn a_session_is_labelled_by_its_remote_and_never_by_its_name() {
    let (_lab, id, work) = titled(&[]);
    assert_ne!(id.0, NAME);
    assert_eq!(labels(&work), [None, Some("TestOrg/Example")]);
}

#[test]
fn a_repeated_start_changes_only_the_labels_it_gives() {
    for (flags, after) in [
        (
            &["--title", "New"][..],
            [Some("New"), Some("TestOrg/Example")],
        ),
        (
            &["--repository-name", "custom"],
            [Some("Fix login"), Some("custom")],
        ),
        (&["--title", "", "--repository-name", ""], [None, None]),
    ] {
        let (lab, id, before) = titled(&["--title", "Fix login"]);
        labelled(&lab, &lab.repo.main, flags).unwrap();
        let (same, work) = lab.heard.next();
        assert_eq!(labels(&work), after);
        assert_eq!((same, &work.files), (id, &before.files));
        assert_ne!(work.report, before.report);
    }
}

#[test]
fn a_repeated_start_with_nothing_new_reports_nothing() {
    let flags = ["--title", "Fix login"];
    let (lab, ..) = titled(&flags);
    labelled(&lab, &lab.repo.main, &[]).unwrap();
    labelled(&lab, &lab.repo.main, &flags).unwrap();
    assert!(lab.heard.no_report());
}

#[test]
fn labels_stay_out_of_diagnostics() {
    let (lab, ..) = titled(&["--title", "Fix login", "--repository-name", "custom"]);
    lab.keeps_private(&[NAME, "Fix login", "TestOrg", "custom"]);
}

/// Two sessions in one worktree with labels of their own, and their reports.
fn two_labelled() -> (Lab, BTreeMap<SessionId, WorkingSet>) {
    let flags = ["--title", "First only", "--repository-name", ""];
    let (lab, first, work) = titled(&flags);
    let second = lab.start("second", &lab.repo.main);
    (lab, BTreeMap::from([(first, work), second]))
}

/// Fails unless both sessions now report anew under the labels they had.
#[track_caller]
fn keep_their_labels(lab: &Lab, before: &BTreeMap<SessionId, WorkingSet>) {
    let after = BTreeMap::from([lab.heard.next(), lab.heard.next()]);
    for (id, work) in before {
        assert_eq!(labels(&after[id]), labels(work));
        assert_ne!(after[id].report, work.report);
    }
}

#[test]
fn a_label_is_only_its_own_sessions() {
    let (_lab, reports) = two_labelled();
    let mut labels: Vec<_> = reports.values().map(labels).collect();
    labels.sort_unstable();
    assert_eq!(
        labels,
        [[None, Some("TestOrg/Example")], [Some("First only"), None]]
    );
}

#[test]
fn labels_survive_a_restart() {
    let (mut lab, reports) = two_labelled();
    lab.restart();
    keep_their_labels(&lab, &reports);
}

#[test]
fn labels_survive_a_new_snapshot() {
    let (lab, reports) = two_labelled();
    edit(&lab.repo, "two", "updated");
    keep_their_labels(&lab, &reports);
}

/// A listener of this kind, whose client is updated while it waits.
fn updated(action: Action) -> (Lab, Listener) {
    let (lab, id) = joined();
    let install = crate::update::tests::Install::new(lab.dir.path());
    let listener = lab.listener(action, &id);
    let pairing = lab.home().path().join("paired.json");
    fs::write(&pairing, "fixture only").unwrap();
    let before = (lab.status(), trail(&lab));
    install.apply(lab.home().path()).unwrap();
    assert!(install.path.with_extension("previous").is_file());
    assert!((lab.status(), trail(&lab)) == before);
    assert_eq!(fs::read(&pairing).unwrap(), b"fixture only");
    lab.service.wakes(&id, changed(7));
    (lab, listener)
}

#[test]
fn a_compatible_update_keeps_a_terminals_listener_and_its_cursor() {
    let (lab, mut listener) = updated(Action::Wait);
    listener.hears_wake(KEY);
    listener.confirms();
    listener.ends();
    assert_eq!(
        (lab.read().as_str(), lab.heard.cursors().last()),
        ("", Some(&7))
    );
}

#[test]
fn a_compatible_update_keeps_a_codex_listener_and_its_cursor() {
    let (lab, mut listener) = updated(Action::Codex);
    let advice = listener.hears().unwrap();
    drop(listener);
    let reads = [lab.read(), lab.read()];
    assert!(matches!(advice, Reply::Advice(Some(7))));
    assert!(reads[0].contains(KEY) && reads[1].is_empty());
    assert_eq!(lab.heard.cursors().last(), Some(&7));
}

/// A session beside two others that share an edited worktree.
fn beside_two() -> (Lab, SessionId) {
    let (lab, id) = joined();
    let text = ORIGINAL.replace("two", "edited");
    fs::write(lab.repo.linked.join(FILE), text).unwrap();
    let _ = ["bob", "also-bob"].map(|name| lab.start(name, &lab.repo.linked));
    (lab, id)
}

/// What the session, known by this registration, sees of a file.
fn view(lab: &Lab, guard: &SessionId, root: &Path, path: &str) -> Reply {
    let request = Request::FileView {
        id: SessionId(NAME.into()),
        checkout: substate_observation::discover(root).unwrap(),
        path: path.into(),
        guard: guard.clone(),
    };
    let stream = lab.connect();
    send(&stream, &request).unwrap();
    crate::read_reply(&mut io::BufReader::new(stream)).unwrap()
}

#[test]
fn a_file_view_counts_each_linked_checkout_once() {
    let (lab, id) = beside_two();
    let Reply::FileView(view) = view(&lab, &id, &lab.repo.main, FILE) else {
        panic!("expected view")
    };
    assert_eq!(view.ranges, vec![vec![[2, 3]]]);
    assert_eq!(view.unplaced, 0);
}

#[test]
fn a_file_view_is_only_of_the_sessions_own_worktree() {
    let (lab, id) = beside_two();
    let outside = view(&lab, &id, &lab.repo.main, "../other");
    let linked = view(&lab, &id, &lab.repo.linked, FILE);
    assert!(matches!(
        [outside, linked],
        [Reply::Error(_), Reply::Error(_)]
    ));
}

#[test]
fn a_file_view_ends_with_the_registration_it_was_opened_for() {
    let (lab, id) = beside_two();
    let _ = [Action::End, Action::Start].map(|action| lab.run(action));
    let after = view(&lab, &id, &lab.repo.main, FILE);
    assert!(matches!(after, Reply::Error(_)));
}

#[test]
fn a_file_view_changes_and_asks_nothing() {
    let (lab, id) = beside_two();
    let before = trail(&lab);
    view(&lab, &id, &lab.repo.main, FILE);
    assert!(trail(&lab) == before);
}

/// A daemon with no account, whose store is its own.
struct Embedded {
    server: Server,
    _dir: tempfile::TempDir,
}

impl Deref for Embedded {
    type Target = Server;

    fn deref(&self) -> &Server {
        &self.server
    }
}

impl Embedded {
    fn new(repo: Repo) -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            server: Self::serve(dir.path(), &Arc::new(repo)),
            _dir: dir,
        }
    }

    fn serve(dir: &Path, repo: &Arc<Repo>) -> Server {
        let home = Home::open(dir.join("home")).unwrap().embedded();
        let clock = session_clock().unwrap();
        Server::start(home, repo, embedded::Local::default(), clock)
    }

    /// A command of the session in the linked worktree.
    #[track_caller]
    fn linked(&self, action: Action) -> String {
        let dir = &self.repo.linked;
        self.session(action, "linked", dir).unwrap()
    }
}

/// The session's edit meets that of a session in the linked worktree, whose
/// branch is pushed as it stands, so it goes first.
fn overlapping() -> Embedded {
    let lab = Embedded::new(repo_with_origin());
    let git = |args: &[&str]| worktrees::git(&lab.repo.linked, args);
    let text = ORIGINAL.replace("two", "first");
    fs::write(lab.repo.linked.join(FILE), text).unwrap();
    git(&["commit", "-qam", "first"]);
    git(&["update-ref", "refs/remotes/origin/topic", "HEAD"]);
    git(&["branch", "--set-upstream-to", "origin/topic"]);
    lab.linked(Action::Start);
    edit(&lab.repo, "two", "second");
    lab.run(Action::Start);
    lab
}

#[test]
fn an_embedded_service_tells_only_the_session_behind() {
    let lab = overlapping();
    // Going first rides along with the next wake: nothing to read yet.
    assert!(lab.linked(Action::Read).is_empty());
    assert!(lab.read().contains("is ahead of you in line"));
}

#[test]
fn a_session_behind_is_woken_once_as_the_first_worktree_withdraws() {
    let (lab, linked) = (overlapping(), Action::Wait);
    lab.read();
    // A listener in another worktree of the repository can wait for it.
    let listen = command(linked, NAME, &lab.repo.linked);
    let woken = lab.woken(listen, || {
        let back = ["reset", "-q", "--hard", &lab.repo.base];
        worktrees::git(&lab.repo.linked, &back);
    });
    assert!(woken.contains("resume."), "{woken}");
    assert!(lab.read().is_empty());
}

#[test]
fn a_session_can_tell_from_another_worktree_but_not_end_from_there() {
    let (lab, said) = (overlapping(), "b caps posts at 10 a day");
    let tell = Action::Keys(tell("linked", said));
    lab.session(tell, NAME, &lab.repo.linked).unwrap();
    let ended = lab.session(Action::End, NAME, &lab.repo.linked);
    let heard = lab.linked(Action::Read);
    assert!(
        heard.contains(&format!("(session {NAME}) tells you: {said}")),
        "{heard}"
    );
    assert!(ended.is_err());
}

#[test]
fn ended_sessions_leave_an_embedded_daemon_with_none() {
    let lab = overlapping();
    lab.linked(Action::End);
    lab.run(Action::End);
    assert!(lab.status().contains("active=0 waits=0"));
}

fn commit(repo: &Repo, text: &str) -> String {
    fs::write(repo.main.join("landed.txt"), text).unwrap();
    worktrees::git(&repo.main, &["add", "landed.txt"]);
    worktrees::git(&repo.main, &["commit", "-qm", text]);
    worktrees::git(&repo.main, &["rev-parse", "HEAD"])
}

/// Tells the session that a key holds this commit, as a deploy with this
/// work or as a plain key, and what it reads.
fn deployed(lab: &Lab, id: &SessionId, at: (u64, &str, &str), landed: Option<&str>) -> String {
    let mut notice = change(at.1, at.0);
    notice.commit = Some(at.2.into());
    notice.deploy = landed.map(|commit| keys::Deploy {
        live: true,
        landed: vec![commit.into()],
    });
    lab.service.tells(id, batch(at.0, notice));
    lab.read()
}

// Another session's deploy waits for the next wake; the session's own wakes
// it, and once told, the next deploy with the same work doesn't.
#[test]
fn a_deploy_wakes_a_session_only_with_work_it_landed() {
    let repo = Repo::new();
    let commits = ["theirs", "ours", "later"].map(|text| commit(&repo, text));
    let [theirs, ours, later] = commits.each_ref().map(String::as_str);
    let lab = Lab::with(repo, |_| ());
    let (id, _) = lab.start(NAME, &lab.repo.main);
    for (at, landed, wakes) in [
        ((1, KEY, theirs), Some(ours), false),
        ((2, KEY, ours), Some(ours), true),
        ((3, KEY, later), Some(ours), false),
        // Another target hasn't been told of this work yet.
        ((4, "deploy/api", later), Some(ours), true),
        // A commit this checkout lacks can't be judged, nor a plain key.
        ((5, "deploy/edge", &"f".repeat(40)), Some(ours), true),
        ((6, KEY, theirs), None, true),
    ] {
        let read = deployed(&lab, &id, at, landed);
        assert_eq!(!read.is_empty(), wakes, "{at:?}: {read}");
        assert_eq!(read.contains(&format!("{} changed", at.1)), wakes);
    }
}

/// A name that both worktrees have, which the linked one's work uses.
fn sharing_a_name() -> Embedded {
    let repo = repo_with_origin();
    let git = |args: &[&str]| worktrees::git(&repo.main, args);
    fs::write(repo.main.join("rule.ts"), "export const LISTED = 1;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "rule"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(&["switch", "-qc", "alice"]);
    worktrees::git(&repo.linked, &["reset", "-q", "--hard", "origin/main"]);
    fs::write(repo.linked.join("feature.ts"), "run(LISTED);\n").unwrap();
    worktrees::git(&repo.linked, &["add", "."]);
    let lab = Embedded::new(repo);
    lab.run(Action::Start);
    lab.linked(Action::Start);
    lab
}

/// What the session that uses the name hears as the other removes it.
fn removes_the_name(lab: &Embedded) -> String {
    let listen = command(Action::Wait, "linked", &lab.repo.linked);
    lab.woken(listen, || {
        let text = "export const other = 1;\n";
        fs::write(lab.repo.main.join("rule.ts"), text).unwrap();
    })
}

#[test]
fn a_removed_name_wakes_the_session_that_uses_it() {
    let woken = removes_the_name(&sharing_a_name());
    let says = format!("alice (session {NAME}) removes LISTED, which your work uses.");
    assert!(woken.starts_with(&says), "{woken}");
}

#[test]
fn a_session_that_removed_a_name_is_told_who_uses_it() {
    let lab = sharing_a_name();
    removes_the_name(&lab);
    let read = lab.read();
    let says = "You removed LISTED, which topic (session linked) still uses.";
    assert!(read.starts_with(says), "{read}");
}

#[test]
fn a_removed_name_is_said_once_to_each() {
    let lab = sharing_a_name();
    removes_the_name(&lab);
    lab.read();
    assert!(lab.read().is_empty());
    assert!(lab.linked(Action::Read).is_empty());
}

#[test]
fn an_embedded_daemon_leaves_what_another_saved() {
    let lab = Embedded::new(Repo::new());
    let path = lab.home.checkpoint(false);
    fs::write(&path, "unrelated checkpoint").unwrap();
    lab.run(Action::Start);
    drop(lab.server);
    assert_eq!(fs::read_to_string(path).unwrap(), "unrelated checkpoint");
}

#[test]
fn an_embedded_daemon_forgets_its_sessions_as_it_stops() {
    let mut lab = Embedded::new(Repo::new());
    lab.run(Action::Start);
    let before = lab.status();
    let repo = lab.repo.clone();
    lab.server.stops();
    lab.server = Embedded::serve(lab._dir.path(), &repo);
    assert!(before.contains("active=1") && lab.status().contains("active=0"));
    assert!(lab.session(Action::Read, NAME, &repo.main).is_err());
}

/// A store that a session reported to, once that pass was scheduled.
fn reported_to() -> (embedded::Local, Registration) {
    let (scenario, mut local) = (Scenario::login(), embedded::Local::default());
    let actor = scenario.actor(&scenario.sessions[0]).unwrap();
    let work = scenario.steps[0].work.clone();
    local.report(&actor, work).unwrap();
    assert!(local.take_changes());
    (local, actor)
}

#[test]
fn embedded_readers_schedule_no_delivery_pass() {
    let (mut local, actor) = reported_to();
    local.wait(&actor, 0).unwrap();
    let list = keys::Operation::State { key: None };
    local.keys(&actor, list).unwrap();
    assert!(!local.take_changes());
}

#[test]
fn an_embedded_end_schedules_one_delivery_pass() {
    let (mut local, actor) = reported_to();
    local.keys(&actor, keys::Operation::End).unwrap();
    assert!(local.take_changes());
    assert!(!local.take_changes());
}

/// A comment another session wrote on `path`, on this line at `commit`.
fn comment(id: u64, path: &str, line: Option<u32>, commit: &str, text: &str) -> Comment {
    Comment {
        id,
        version: 1,
        path: path.into(),
        anchor: line.map(|line| Anchor {
            lines: substate_testkit::lines(line..=line),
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

/// A session that edited this line of the file, with comments on that, on
/// line 6, on the file, on its folder and on another.
fn commented(edited: &str) -> (Lab, SessionId) {
    let lab = Lab::new();
    *lab.service.comments.lock().unwrap() = vec![
        comment(1, "src/", None, &lab.repo.base, "No default exports."),
        comment(2, FILE, None, &lab.repo.base, "Generated by gen.ts."),
        comment(3, FILE, Some(6), &lab.repo.base, "Six must stay last."),
        comment(4, "docs/", None, &lab.repo.base, "Plain words."),
    ];
    edit(&lab.repo, edited, "edited");
    let (id, _) = lab.start(NAME, &lab.repo.main);
    (lab, id)
}

// The file's and the directory's ride along or are read before a push; the
// one on lines wakes once the session changes those lines, and only then.
#[test]
fn a_comment_wakes_the_session_that_changes_its_lines() {
    let (lab, _) = commented("one");
    let woken = lab.wakes_to(|| {
        // Elsewhere in the file it only listens on.
        edit(&lab.repo, "two", "edited");
        lab.heard.next();
        assert!(lab.status().contains("waits=1 "));
        edit(&lab.repo, "six", "edited");
    });
    let lines: Vec<&str> = woken.lines().collect();
    assert_eq!(lines.len(), 3, "{woken}");
    assert!(lines[0].contains("c3 on src/file with spaces line 6, which you are changing: Six"));
    assert!(lines[1].contains("c2 on src/file with spaces: Generated"));
    assert!(lines[2].contains("c1 on src/: No default"));
}

#[test]
fn what_became_of_a_heard_comment_is_asked_once_before_a_push() {
    let (lab, _) = commented("six");
    let [heard, asked, after] = [(); 3].map(|()| lab.read());
    assert!(heard.contains("Six must stay last."), "{heard}");
    assert!(!asked.contains("Six must"), "{asked}");
    assert!(asked.contains("You heard c1, c2 and c3."), "{asked}");
    assert!(asked.contains("changed the lines c3 is about"), "{asked}");
    assert_eq!(after, "");
}

#[test]
fn a_restart_repeats_no_comment() {
    let (mut lab, _) = commented("six");
    let _ = [(); 2].map(|()| lab.read());
    lab.restart();
    assert_eq!(lab.read(), "");
}

/// A session that edits the line of a disputed comment and of its own.
fn disputed() -> (Lab, SessionId) {
    let lab = Lab::new();
    let mut disputed = comment(1, FILE, Some(2), &lab.repo.base, "It never retries.");
    disputed.disputed = Some("It retries twice.".into());
    let mut mine = comment(2, FILE, Some(2), &lab.repo.base, "Mine.");
    mine.own = true;
    *lab.service.comments.lock().unwrap() = vec![disputed, mine];
    edit(&lab.repo, "two", "edited");
    let (id, _) = lab.start(NAME, &lab.repo.main);
    lab.heard.connected();
    (lab, id)
}

#[test]
fn a_disputed_comment_wakes_no_one_and_is_shown_with_the_next_wake() {
    let (lab, id) = disputed();
    let woken = lab.wakes_to(|| lab.service.wakes(&id, changed(5)));
    let says = "It never retries. Disputed, another session says: It retries";
    assert!(woken.starts_with(&format!("{KEY} changed")), "{woken}");
    assert!(woken.contains(says), "{woken}");
    // An author hears nothing of its own.
    assert!(!woken.contains("Mine."), "{woken}");
}

#[test]
fn a_computers_name_is_offered_until_taken_and_not_forever() {
    let attempts = |taken_at: usize| {
        let (mut tries, mut slept) = (0, vec![]);
        let offer = || {
            tries += 1;
            if tries == taken_at { Ok(()) } else { Err(()) }
        };
        super::persist([2, 10], |pause| slept.push(pause.as_secs()), offer);
        (tries, slept)
    };
    assert_eq!(attempts(1), (1, vec![]));
    assert_eq!(attempts(2), (2, vec![2]));
    assert_eq!(attempts(9), (3, vec![2, 10]));
}
