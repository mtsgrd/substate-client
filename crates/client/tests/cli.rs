//! Exercise the real binary and private Unix socket in isolated directories.
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::ops::Deref;
use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};
use substate_protocol::diagnostics::{Diagnostic, Event, Mode};

#[path = "../../../tests/fixtures/worktrees.rs"]
mod worktrees;
use worktrees::Repo;

const ADVANCE: &str = "fixture advance";
const STATUS: &str = "daemon status";
const EXPIRY: &str = "watch --session expiry";
const LOGIN: &str = "watch --session login";
const BOTH: &str = "watch --session login --session expiry";
/// Far more than anything here takes, even on a busy machine.
const LIMIT: Duration = Duration::from_secs(20);

// Resolve Bazel's runfile or the source build's binary before changing cwd.
fn cli_path() -> PathBuf {
    let path = std::env::var("SUBSTATE_CLI")
        .or_else(|_| std::env::var("CARGO_BIN_EXE_substate"))
        .ok()
        .or_else(|| option_env!("CARGO_BIN_EXE_substate").map(str::to_owned))
        .expect("missing Substate test binary");
    std::path::absolute(path).unwrap()
}

/// Fails with what `check` last saw unless it is satisfied in time.
#[track_caller]
fn eventually(mut check: impl FnMut() -> Result<(), String>) {
    let deadline = Instant::now() + LIMIT;
    while let Err(saw) = check() {
        assert!(Instant::now() < deadline, "{saw}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A command that runs, and is killed with the test that started it.
struct Started(Child);

/// How a command ended.
struct Ended {
    ok: bool,
    out: String,
    err: String,
}

impl Started {
    fn from(command: &mut Command) -> Self {
        Self(command.spawn().unwrap())
    }

    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    // It runs on for longer than a daemon takes to start or fail to.
    fn stays(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            assert!(self.runs(), "the listener ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[track_caller]
    fn finish(mut self) -> Ended {
        fn all(from: Option<impl Read>) -> String {
            let mut bytes = vec![];
            from.map(|mut pipe| pipe.read_to_end(&mut bytes));
            String::from_utf8(bytes).unwrap()
        }
        let deadline = Instant::now() + LIMIT;
        while self.runs() {
            assert!(Instant::now() < deadline, "CLI timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        Ended {
            ok: self.0.wait().unwrap().success(),
            out: all(self.0.stdout.take()),
            err: all(self.0.stderr.take()),
        }
    }

    /// What it printed, once it has succeeded.
    #[track_caller]
    fn prints(self) -> String {
        let ended = self.finish();
        assert!(ended.ok, "{}", ended.err);
        ended.out
    }

    /// What it said on its way out, once it has failed.
    #[track_caller]
    fn fails(self) -> String {
        let ended = self.finish();
        assert!(!ended.ok, "{}", ended.out);
        ended.err
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Run {
    home: PathBuf,
    parent: tempfile::TempDir,
}

impl Run {
    fn new() -> Self {
        let parent = tempfile::tempdir().unwrap();
        Self {
            home: parent.path().join("home"),
            parent,
        }
    }

    /// `substate` with the words of this line.
    fn command(&self, line: &str) -> Command {
        let mut cmd = Command::new(cli_path());
        cmd.env("HOME", self.parent.path())
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("SUBSTATE_FIXTURE", "login")
            .env("SUBSTATE_HOME", &self.home)
            .args(line.split_whitespace())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// As a person runs it: with no scenario, in the default home.
    fn plain(&self, line: &str) -> Command {
        let mut cmd = self.command(line);
        cmd.env_remove("SUBSTATE_FIXTURE")
            .env_remove("SUBSTATE_HOME");
        cmd
    }

    fn start(&self, line: &str) -> Started {
        Started::from(&mut self.command(line))
    }

    #[track_caller]
    fn cli(&self, line: &str) -> String {
        self.start(line).prints()
    }

    #[track_caller]
    fn fails(&self, line: &str) -> String {
        self.start(line).fails()
    }

    /// A listener, once the daemon's status shows it.
    #[track_caller]
    fn listener(&self, line: &str, status: &str) -> Started {
        let started = self.start(line);
        self.until(status);
        started
    }

    #[track_caller]
    fn until(&self, expected: &str) {
        eventually(|| {
            let status = self.cli(STATUS);
            let shown = status.contains(expected);
            shown
                .then_some(())
                .ok_or(format!("expected {expected}, got {status}"))
        });
    }

    /// Two restarts, each over once the status shows this.
    #[track_caller]
    fn restarts_twice(&self, status: &str) {
        for _ in 0..2 {
            self.cli("daemon restart");
            self.until(status);
        }
    }

    fn daemon_pid(&self) -> String {
        let status = self.cli(STATUS);
        let pid = status
            .split_whitespace()
            .find_map(|word| word.strip_prefix("pid="))
            .expect("a running daemon");
        pid.to_owned()
    }

    // Kill the daemon as a crash would, and return its pid.
    fn kill_daemon(&self) -> String {
        let pid = self.daemon_pid();
        kill(&pid);
        pid
    }

    /// As above, while no listener can start another until the lock goes.
    fn kill_daemon_held(&self) -> (String, fs::File) {
        let pid = self.daemon_pid();
        let startup = self.lock("startup.lock");
        kill(&pid);
        // The daemon's socket stops answering, whatever holds the lock.
        eventually(|| match UnixStream::connect(self.socket()) {
            Ok(_) => Err("the daemon outlived its kill".into()),
            Err(_) => Ok(()),
        });
        fs::remove_file(self.socket()).unwrap();
        (pid, startup)
    }

    /// Lets a listener meet a socket in the daemon's place that hangs up.
    fn hangs_up(&self, startup: fs::File) {
        let going = UnixListener::bind(self.socket()).unwrap();
        drop(startup);
        going.accept().unwrap();
    }

    fn lock(&self, name: &str) -> fs::File {
        let file = fs::File::open(self.home.join(name)).unwrap();
        file.lock().unwrap();
        file
    }

    // Wait for a daemon other than `killed` to report `expected`.
    #[track_caller]
    fn until_restarted(&self, killed: &str, expected: &str) {
        eventually(|| {
            // The killed one can take this connection and never answer it.
            let Ended { out, err, .. } = self.start(STATUS).finish();
            let status = out + &err;
            let other = !status.contains(&format!("pid={killed} "));
            (other && status.contains(expected))
                .then_some(())
                .ok_or(format!("expected {expected} after {killed}, got {status}"))
        });
    }

    fn diagnostics(&self) -> Vec<Event> {
        self.cli("daemon diagnostics")
            .lines()
            .map(|line| {
                let diagnostic: Diagnostic = serde_json::from_str(line).unwrap();
                assert_eq!(diagnostic.mode, Mode::Fixture);
                diagnostic.event
            })
            .collect()
    }

    fn count(&self, event: Event) -> usize {
        self.diagnostics().iter().filter(|&&e| e == event).count()
    }

    fn collision(&self) {
        for name in ["login", "billing", "expiry"] {
            self.cli(&format!("start --session {name}"));
            self.cli(ADVANCE);
        }
    }

    fn socket(&self) -> PathBuf {
        self.home.join("daemon.sock")
    }

    fn user(&self) -> &Path {
        self.parent.path()
    }

    fn default_home(&self) -> PathBuf {
        self.user().join(".substate")
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.socket().exists() {
            let _ = self.command("daemon stop").output();
        }
    }
}

// Not the kill command: CI's sandbox has none on its PATH.
fn kill(pid: &str) {
    let pid = rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

fn none_exist(dir: &Path, names: &[&str]) -> bool {
    names.iter().all(|name| !dir.join(name).exists())
}

/// What running each of these fails with. None of them starts anything.
#[track_caller]
fn all_fail(lines: &[&str]) {
    let run = Run::new();
    for line in lines {
        let ended = run.start(line).finish();
        assert!(!ended.ok && ended.out.is_empty(), "{line}");
    }
    assert!(!run.home.exists());
}

/// Sessions whose edits overlap: expiry is behind login, and unread.
fn overlapping() -> Run {
    let run = Run::new();
    run.collision();
    run
}

/// A session with nothing to hear yet, and its listener.
fn listening() -> (Run, Started) {
    let run = Run::new();
    run.cli("start --session expiry");
    let watch = run.listener(EXPIRY, "waits=1");
    (run, watch)
}

/// One listener for two sessions, once the overlap has been read.
fn listening_for_both() -> (Run, Started) {
    let run = overlapping();
    run.cli(BOTH);
    let watch = run.listener(BOTH, "active=3 waits=2");
    (run, watch)
}

#[test]
fn concurrent_cold_starts_share_one_daemon() {
    let run = Run::new();
    for start in [(); 12].map(|()| run.start("start --session login")) {
        start.prints();
    }
    assert!(run.cli(STATUS).contains("active=1 waits=0 step=0"));
    assert_eq!(run.diagnostics(), [Event::DaemonStart, Event::WatchStart]);
}

#[test]
fn a_daemon_keeps_what_it_makes_private() {
    let run = Run::new();
    run.cli("start --session login");
    let kind = run.socket().metadata().unwrap().file_type();
    assert_eq!(mode(&run.home), 0o700);
    assert_eq!(mode(&run.socket()), 0o600);
    assert_eq!(mode(&run.home.join("login.json")), 0o600);
    assert!(kind.is_socket());
}

#[test]
fn a_second_daemon_is_refused_and_leaves_the_first() {
    let run = Run::new();
    run.cli("start --session login");
    let status = run.cli(STATUS);
    run.fails("--serve");
    assert_eq!(run.cli(STATUS), status);
}

#[test]
fn a_stopped_daemon_leaves_no_socket() {
    let run = Run::new();
    run.cli("start --session login");
    run.cli("daemon stop");
    assert_eq!(run.cli(STATUS), "stopped\n");
    assert!(!run.socket().exists());
}

#[test]
fn disconnecting_before_sending_a_request_keeps_the_daemon_alive() {
    let run = Run::new();
    run.cli("start --session login");
    let before = run.cli(STATUS);
    for _ in 0..16 {
        drop(UnixStream::connect(run.socket()).unwrap());
    }
    assert_eq!(run.cli(STATUS), before);
}

/// One whose home was made by hand, with these permissions.
fn with_home(mode: u32) -> Run {
    let run = Run::new();
    fs::create_dir(&run.home).unwrap();
    fs::set_permissions(&run.home, fs::Permissions::from_mode(mode)).unwrap();
    run
}

#[test]
fn a_home_others_can_read_is_refused() {
    with_home(0o700).cli(STATUS);
    with_home(0o755).fails(STATUS);
}

#[test]
fn a_symlinked_home_is_refused() {
    let run = with_home(0o700);
    let link = run.home.join("link");
    symlink(&run.home, &link).unwrap();
    Started::from(run.command(STATUS).env("SUBSTATE_HOME", link)).fails();
}

#[test]
fn a_file_in_the_sockets_place_is_kept() {
    let run = with_home(0o700);
    fs::write(run.socket(), "retain").unwrap();
    run.fails("start --session login");
    assert_eq!(fs::read_to_string(run.socket()).unwrap(), "retain");
}

#[test]
fn going_first_does_not_end_a_listener() {
    let run = Run::new();
    let mut login = run.listener(LOGIN, "active=1 waits=1");
    run.collision();
    run.until("active=3 waits=1");
    assert!(login.runs());
}

#[test]
fn a_session_hears_of_an_edit_made_before_it_listened() {
    assert!(overlapping().cli(EXPIRY).contains("ahead of you in line"));
}

#[test]
fn a_cleared_overlap_wakes_the_session_behind_in_one_line() {
    let run = overlapping();
    run.cli(EXPIRY);
    let expiry = run.listener(EXPIRY, "active=3 waits=1");
    run.cli(ADVANCE);
    let output = expiry.prints();
    assert!(output.contains("resume"));
    assert_eq!(output.lines().count(), 1);
    assert_eq!(run.count(Event::Changed), 4);
}

#[test]
fn a_checkpoint_names_no_paths() {
    let run = overlapping();
    let checkpoint = fs::read_to_string(run.home.join("login.json")).unwrap();
    assert!(!checkpoint.contains("src/"));
}

/// `watch --follow` for both sessions, and the lines it prints.
struct Follow {
    child: Started,
    lines: mpsc::Receiver<String>,
}

impl Follow {
    fn new(run: &Run) -> Self {
        let mut child = run.start("watch --follow --session login --session expiry");
        let (send, lines) = mpsc::channel();
        let stdout = BufReader::new(child.0.stdout.take().unwrap());
        std::thread::spawn(move || {
            let mut read = stdout.lines().map_while(Result::ok);
            read.try_for_each(|line| send.send(line))
        });
        Self { child, lines }
    }

    #[track_caller]
    fn hears(&self, text: &str) {
        loop {
            let line = self.lines.recv_timeout(LIMIT).unwrap();
            assert!(!line.contains("This watch has ended"), "{line}");
            if line.contains(text) {
                return;
            }
        }
    }
}

#[test]
fn a_followed_watch_prints_each_wake_and_listens_on() {
    let run = overlapping();
    let mut follow = Follow::new(&run);
    follow.hears("ahead of you in line");
    run.until("active=3 waits=2");
    run.cli(ADVANCE);
    follow.hears("resume");
    run.until("active=3 waits=2");
    assert!(follow.child.runs());
}

#[test]
fn a_newer_listener_ends_a_followed_watch() {
    let run = overlapping();
    let follow = Follow::new(&run);
    follow.hears("ahead of you in line");
    run.until("active=3 waits=2");
    let _newer = run.start(BOTH);
    follow.hears("A newer listener now waits for");
    assert!(follow.child.finish().ok);
}

#[test]
fn a_wake_for_one_of_several_sessions_says_which_and_how_to_rearm() {
    let ended = overlapping().start(BOTH).finish();
    let (head, said) = ended.out.split_once('\n').unwrap();
    let names = |session: &str| head.contains(&format!("session {session}"));
    assert!(ended.ok && head.starts_with("For "), "{head}");
    assert!(names("login") || names("expiry"), "{head}");
    assert!(said.contains("ahead of you in line"), "{said}");
    assert!(ended.err.contains(&format!("substate {BOTH}")));
}

#[test]
fn the_first_wake_ends_the_wait_of_every_session() {
    let (run, watch) = listening_for_both();
    run.cli(ADVANCE);
    assert!(watch.prints().contains("resume"));
    run.until("active=3 waits=0");
}

#[test]
fn a_watch_of_several_sessions_prints_no_json() {
    overlapping().fails(&format!("{BOTH} --json"));
}

#[test]
fn a_listener_for_several_sessions_keeps_those_no_newer_one_took() {
    let (run, older) = listening_for_both();
    let _newer = run.listener(LOGIN, "active=3 waits=2");
    let _last = run.start(EXPIRY);
    let ended = older.finish();
    // Had it stopped when login was taken, it would name login alone. The
    // two can take over in either order.
    let took = |names: &str| {
        let says = format!("A newer listener now waits for {names}. Don't rearm this one.");
        ended.err.contains(&says)
    };
    assert!(ended.ok);
    assert!(
        took("login, expiry") || took("expiry, login"),
        "{}",
        ended.err
    );
}

#[test]
fn a_newer_listener_takes_over_and_the_older_is_not_rearmed() {
    let (run, older) = listening();
    let _newer = run.start(EXPIRY);
    let Ended { ok, err, .. } = older.finish();
    assert!(ok && !err.contains("rearm it"), "{err}");
    assert!(err.contains("A newer listener now waits for expiry. Don't rearm this one."));
    run.until("waits=1");
}

#[test]
fn a_cancelled_listener_leaves_its_session_active() {
    let (run, watch) = listening();
    drop(watch);
    run.until("active=1 waits=0");
}

#[test]
fn ending_a_session_ends_its_listener_as_asked() {
    let (run, watch) = listening();
    run.cli("end --session expiry");
    let Ended { ok, err, .. } = watch.finish();
    assert!(ok, "{err}");
    assert_eq!(err.trim_end(), "Ended: expiry. Don't rearm this one.");
    run.until("active=0 waits=0");
}

#[test]
fn ending_one_session_leaves_its_listener_waiting_for_the_others() {
    let (run, watch) = listening_for_both();
    run.cli("end --session login");
    run.until("active=2 waits=1");
    run.cli("end --session expiry");
    let Ended { ok, err, .. } = watch.finish();
    assert!(ok, "{err}");
    assert!(err.contains("Ended: login, expiry. Don't rearm"), "{err}");
}

/// One whose daemon crashed after a wake that could not be printed.
fn crashed() -> Run {
    let run = Run::new();
    // Own the process we crash. All other tests let the CLI start it.
    let daemon = run.start("--serve");
    run.until("running");
    run.collision();
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader); // guarantee a broken pipe before the CLI can print
    let writer = std::os::fd::OwnedFd::from(writer);
    Started::from(run.command(EXPIRY).stdout(writer)).fails();
    run.until("waits=0");
    drop(daemon);
    assert!(run.socket().exists());
    run
}

#[test]
fn a_wake_that_was_not_printed_is_replayed_after_a_crash() {
    let run = crashed();
    let replay = run.cli(EXPIRY);
    assert!(replay.contains("Replaying") && replay.contains("ahead of you in line"));
    assert!(run.diagnostics().contains(&Event::Recovered));
}

#[test]
fn a_wake_that_was_printed_is_not_repeated_after_a_restart() {
    let run = overlapping();
    run.cli(EXPIRY);
    run.cli(ADVANCE);
    run.cli("daemon restart");
    let resume = run.cli(EXPIRY);
    assert!(resume.contains("resume"));
    assert_eq!(resume.lines().count(), 1);
}

#[test]
fn a_listener_starts_a_killed_daemon_again_and_still_wakes() {
    let (run, watch) = listening();
    let killed = run.kill_daemon();
    run.until_restarted(&killed, "waits=1");
    run.collision();
    assert!(watch.prints().contains("ahead of you in line"));
}

// On Linux a killed daemon's socket and lock can outlast its connections.
#[test]
fn a_listener_waits_for_a_killed_daemon_to_go() {
    let (run, mut watch) = listening();
    let (killed, startup) = run.kill_daemon_held();
    let owner = run.lock("daemon.lock");
    run.hangs_up(startup);
    watch.stays();
    drop(owner);
    run.until_restarted(&killed, "waits=1");
}

#[test]
fn two_listeners_start_one_daemon_between_them() {
    let run = Run::new();
    run.cli("start --session login");
    run.cli("start --session expiry");
    let mut watches = [LOGIN, EXPIRY].map(|watch| run.start(watch));
    run.until("waits=2");
    let killed = run.kill_daemon();
    // A second daemon could not bind: its listener would end with the error.
    run.until_restarted(&killed, "waits=2");
    assert!(watches.iter_mut().all(Started::runs));
}

/// Listeners of both kinds, and the command of each.
fn both_kinds() -> (Run, [(&'static str, Started); 2]) {
    let run = Run::new();
    run.cli("start --session login");
    run.cli("start --session expiry");
    let kinds = [EXPIRY, "watch --follow --session login"];
    let watches = kinds.map(|line| (line, run.start(line)));
    run.until("waits=2");
    (run, watches)
}

#[test]
fn a_restart_keeps_every_listener() {
    let (run, mut watches) = both_kinds();
    run.cli("daemon restart");
    run.until("waits=2");
    assert!(watches.iter_mut().all(|(_, watch)| watch.runs()));
}

#[test]
fn a_stop_ends_every_listener_and_says_how_to_listen_again() {
    let (run, watches) = both_kinds();
    run.cli("daemon stop");
    for (line, watch) in watches {
        let says = format!("the daemon was stopped. Listen again with: substate {line}");
        let said = watch.fails();
        assert!(said.contains(&says), "{said}");
    }
    assert_eq!(run.cli(STATUS), "stopped\n");
}

#[test]
fn the_next_daemon_clears_the_stop() {
    let (run, _watch) = listening();
    run.cli("daemon stop");
    run.cli("start --session expiry");
    assert!(!run.home.join("stopped").exists());
}

#[test]
fn a_listener_starts_its_daemon_again_only_once() {
    let (run, watch) = listening();
    let killed = run.kill_daemon();
    run.until_restarted(&killed, "waits=1");
    run.kill_daemon();
    watch.fails();
    assert_eq!(run.cli(STATUS), "stopped\n");
}

#[test]
fn a_listener_ends_with_the_error_when_its_daemon_will_not_start_again() {
    let (run, watch) = listening();
    let (_, startup) = run.kill_daemon_held();
    // No daemon can bind here.
    symlink(run.home.join("elsewhere"), run.socket()).unwrap();
    drop(startup);
    let said = watch.fails();
    assert!(said.contains("daemon failed to start"), "{said}");
}

#[test]
fn wait_cancels_when_its_caller_exits() {
    let run = Run::new();
    let mut caller = Command::new("sh");
    caller
        .args(["-c", r#""$1" watch --session login & read -r line"#, "sh"])
        .arg(cli_path())
        .env("SUBSTATE_FIXTURE", "login")
        .env("SUBSTATE_HOME", &run.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut caller = Started::from(&mut caller);
    run.until("waits=1");
    drop(caller.0.stdin.take());
    caller.0.wait().unwrap();
    run.until("active=1 waits=0");
}

const CODEX: &str = r#"#!/bin/sh
if test "$1" = app-server; then
    read -r init || exit 1
    if test -f "$SUBSTATE_HOME/silent"; then
        echo 'silent' >> "$SUBSTATE_HOME/probes"
        read -r never
    fi
    echo '{"id":1,"result":{}}'
    read -r initialized || exit 1
    echo init >> "$SUBSTATE_HOME/servers"
    while read -r request; do
    case "$request" in *'"itemsView":"notLoaded"'*) ;; *) exit 1;; esac
    if test -f "$SUBSTATE_HOME/busy"; then
        echo 'busy' >> "$SUBSTATE_HOME/probes"
        echo '{"id":2,"result":{"data":[{"itemsView":"notLoaded","status":"interrupted","completedAt":null}]}}'
    else
        turn=first
        if test -f "$SUBSTATE_HOME/next-turn"; then turn=next; fi
        printf '{"id":2,"result":{"data":[{"id":"%s","itemsView":"notLoaded","status":"completed","completedAt":123}]}}\n' "$turn"
    fi
    done
    exit 0
fi
test "$1" = queue || exit 2
if test -f "$SUBSTATE_HOME/unloaded"; then
    echo 'Error: failed to queue session message: thread/queue/add failed: direct app-server input is not allowed for unloaded spawned sub-agents (code -32600)' >&2
    exit 1
fi
if test -f "$SUBSTATE_HOME/unknown"; then
    echo 'Error: lost response (private details)' >&2
    exit 1
fi
echo "$@" >> "$SUBSTATE_HOME/queue"
"#;

/// A folder with the stand-in for Codex's CLI, which tests share while any
/// uses it. macOS checks each new program before it first runs, one at a
/// time: with one per test, they would all queue for that.
fn stand_in() -> Arc<tempfile::TempDir> {
    static SHARED: Mutex<Weak<tempfile::TempDir>> = Mutex::new(Weak::new());
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    shared.upgrade().unwrap_or_else(|| {
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let codex = dir.path().join("codex");
        fs::write(&codex, CODEX).unwrap();
        fs::set_permissions(codex, fs::Permissions::from_mode(0o700)).unwrap();
        *shared = Arc::downgrade(&dir);
        dir
    })
}

/// The agent's commands inside Codex Desktop, with a stand-in for its CLI.
/// Files in the home steer that: `busy`, `next-turn`, `silent`, `unloaded`, `unknown`.
struct Codex(Run, Arc<tempfile::TempDir>);

impl Deref for Codex {
    type Target = Run;

    fn deref(&self) -> &Run {
        &self.0
    }
}

impl Codex {
    fn new(run: Run) -> Self {
        let codex = Self(run, stand_in());
        let file = codex.turn_file();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "").unwrap();
        codex
    }

    fn in_thread(&self, line: &str) -> Command {
        let mut cmd = self.command(line);
        cmd.env("CODEX_HOME", &self.home)
            .env("CODEX_THREAD_ID", "test-thread")
            .env("PATH", self.1.path());
        cmd
    }

    /// The background watch.
    fn watch(&self) -> Started {
        Started::from(&mut self.in_thread(EXPIRY))
    }

    /// The same, once the daemon's status shows it.
    fn waiting(&self, status: &str) -> Started {
        let watch = self.watch();
        self.until(status);
        watch
    }

    /// The read the agent runs on a reminder.
    fn reading(&self) -> Started {
        Started::from(&mut self.in_thread("watch --now --session expiry"))
    }

    #[track_caller]
    fn read(&self) -> String {
        self.reading().prints()
    }

    /// The same, having checked that reading again repeats nothing.
    #[track_caller]
    fn read_once(&self) -> String {
        let said = self.read();
        assert_eq!(self.read(), "");
        said
    }

    fn turn_file(&self) -> PathBuf {
        self.home
            .join("sessions/2026/12/18/rollout-example-test-thread.jsonl")
    }

    /// The thread completes another turn. Its writer keeps the file open.
    fn next_turn(&self) -> fs::File {
        self.put("next-turn");
        let mut options = fs::OpenOptions::new();
        let mut writer = options.append(true).open(self.turn_file()).unwrap();
        writeln!(writer, "unread test content").unwrap();
        writer
    }

    fn put(&self, name: &str) {
        fs::write(self.home.join(name), "").unwrap();
    }

    fn remove(&self, name: &str) {
        fs::remove_file(self.home.join(name)).unwrap();
    }

    /// What the stand-in wrote here, if it did.
    fn wrote(&self, name: &str) -> String {
        fs::read_to_string(self.home.join(name)).unwrap_or_default()
    }

    fn reminders(&self) -> usize {
        self.wrote("queue").lines().count()
    }

    /// Waits for a listener to say that its reminder was rejected.
    #[track_caller]
    fn rejects(&self, watch: &mut Started) {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let err = watch.0.stderr.as_mut().unwrap();
        let mut fds = [PollFd::new(err, PollFlags::IN)];
        let timeout = Timespec::try_from(LIMIT).unwrap();
        assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
        let mut message = String::new();
        BufReader::new(err).read_line(&mut message).unwrap();
        assert!(message.contains("substate watch --now --session expiry"));
        assert!(!message.contains("thread/queue"));
        assert!(!self.home.join("codex-test-thread").exists());
        assert_eq!(self.count(Event::Acknowledged), 0);
        assert!(watch.runs());
    }
}

/// A thread with nothing to hear yet, and its listener.
fn idle() -> (Codex, Started) {
    let run = Run::new();
    run.cli("start --session expiry");
    let codex = Codex::new(run);
    let watch = codex.waiting("waits=1");
    (codex, watch)
}

/// A thread with one reminder of an overlap it hasn't read.
fn reminded() -> Codex {
    let codex = Codex::new(overlapping());
    codex.watch().prints();
    codex
}

/// A thread in the middle of a turn, whose listener has advice for it.
fn busy() -> (Codex, Started) {
    asked("busy")
}

/// A thread whose listener has advice for it and asked Codex about its turn,
/// which is in the `state` its stand-in knows.
fn asked(state: &str) -> (Codex, Started) {
    let codex = Codex::new(overlapping());
    codex.put(state);
    let mut watch = codex.watch();
    eventually(|| {
        assert!(watch.runs());
        let probed = !codex.wrote("probes").is_empty();
        probed.then_some(()).ok_or("never asked".into())
    });
    assert_eq!(codex.reminders(), 0);
    (codex, watch)
}

/// A thread that takes no reminder now, and its listener.
fn unloaded() -> (Codex, Started) {
    let codex = Codex::new(overlapping());
    codex.put("unloaded");
    let mut watch = codex.watch();
    codex.rejects(&mut watch);
    (codex, watch)
}

#[test]
fn reading_and_rearming_leave_an_idle_threads_one_listener() {
    let (codex, _watch) = idle();
    let mut says = codex.in_thread(EXPIRY);
    says.args(["--doing", "Wait for review"]);
    let again = [codex.reading(), codex.watch(), Started::from(&mut says)];
    assert_eq!(again.map(Started::prints), ["", "", ""]);
    codex.until("waits=1");
}

#[test]
fn an_overlap_is_one_reminder_and_two_reads_say_it_once() {
    let (codex, watch) = idle();
    codex.collision();
    watch.prints();
    let reads = [codex.reading(), codex.reading()].map(Started::prints);
    assert_eq!(reads.concat().matches("ahead of you in line").count(), 1);
    assert_eq!(codex.reminders(), 1);
    codex.until("waits=0");
}

#[test]
fn a_rearmed_watch_reminds_the_thread_again() {
    let codex = reminded();
    codex.read();
    let watch = codex.waiting("active=3 waits=1");
    codex.cli(ADVANCE);
    watch.prints();
    assert!(codex.read_once().contains("resume"));
    assert_eq!(codex.reminders(), 2);
}

#[test]
fn a_terminal_and_codex_follow_restarts_without_duplicate_delivery() {
    let (codex, desktop) = idle();
    // Only the listener of a session that was started follows a restart.
    codex.cli("start --session login");
    let _terminal = codex.listener(LOGIN, "active=2 waits=2");
    codex.restarts_twice("active=2 waits=2");
    codex.collision();
    desktop.prints();
    assert!(codex.read_once().contains("ahead of you in line"));
    assert_eq!(codex.reminders(), 1);
}

#[test]
fn a_restart_during_a_busy_turn_reminds_no_one() {
    let (codex, _watch) = busy();
    codex.cli("daemon restart");
    codex.until("waits=1");
    assert_eq!(codex.reminders(), 0);
}

#[test]
fn advice_unread_at_a_restart_waits_for_the_busy_turn_to_end() {
    let (codex, watch) = busy();
    codex.cli("daemon restart");
    codex.until("waits=1");
    codex.remove("busy");
    let _writer = codex.next_turn();
    watch.prints();
    assert!(codex.read_once().contains("ahead of you in line"));
}

#[test]
fn ending_an_idle_watch_exits_without_a_reminder() {
    let (codex, watch) = idle();
    codex.cli("end --session expiry");
    assert_eq!(watch.prints(), "");
    assert_eq!(codex.reminders(), 0);
    codex.until("active=0 waits=0");
}

#[test]
fn ending_a_session_ends_a_watch_that_codex_never_answers() {
    let (codex, watch) = asked("silent");
    codex.cli("end --session expiry");
    assert_eq!(watch.prints(), "");
}

#[test]
fn ended_session_ignores_queued_reminders_and_rearming() {
    let codex = reminded();
    codex.cli("end --session expiry");
    let after = [codex.reading(), codex.watch()].map(Started::prints);
    assert_eq!(after, ["", ""]);
    assert!(codex.cli(STATUS).contains("active=2 waits=0"));
    assert_eq!(codex.reminders(), 1);
}

#[test]
fn a_busy_thread_is_asked_again_only_on_its_own_events() {
    let (codex, watch) = busy();
    codex.until("waits=1");
    let other = codex
        .turn_file()
        .with_file_name("rollout-example-other.jsonl");
    fs::write(other, "other").unwrap();
    // More advice and retirement both reach the daemon meanwhile.
    codex.cli(ADVANCE);
    codex.cli("end --session expiry");
    watch.prints();
    assert_eq!(
        (codex.wrote("probes").as_str(), codex.reminders()),
        ("busy\n", 0)
    );
}

/// A thread whose busy turn ended with advice of two overlaps unread.
fn turned() -> Codex {
    let (codex, watch) = busy();
    codex.cli(ADVANCE);
    codex.remove("busy");
    let _writer = codex.next_turn();
    watch.prints();
    codex
}

#[test]
fn a_listener_asks_one_app_server_through_a_busy_turn() {
    assert_eq!(turned().wrote("servers"), "init\n");
}

#[test]
fn a_busy_turn_leaves_unread_advice_for_one_idle_reminder() {
    let codex = turned();
    codex.watch().prints();
    assert_eq!(codex.reminders(), 1);
    assert!(codex.read().contains("resume"));
}

#[test]
fn a_rejected_reminder_leaves_the_advice_to_be_read() {
    let (codex, _watch) = unloaded();
    assert!(codex.read().contains("ahead of you in line"));
}

/// A thread that took the second reminder, of advice that came after the
/// first was rejected and read.
fn retried() -> Codex {
    let (codex, watch) = unloaded();
    codex.read();
    codex.watch().prints();
    codex.cli(ADVANCE);
    codex.remove("unloaded");
    let _writer = codex.next_turn();
    watch.prints();
    codex.watch().prints();
    codex
}

#[test]
fn a_rejected_queue_retries_on_a_new_completed_turn_and_delivers_once() {
    let codex = retried();
    assert_eq!(codex.reminders(), 1);
    assert!(codex.read_once().contains("resume"));
}

#[test]
fn a_retried_reminder_is_counted_once_at_each_step() {
    let codex = retried();
    codex.read();
    let counted = [Event::QueueFailed, Event::Queued, Event::Consumed];
    assert_eq!(counted.map(|event| codex.count(event)), [1, 1, 1]);
}

#[test]
fn repeated_queue_rejections_keep_one_watcher_until_retirement() {
    let (codex, mut watch) = unloaded();
    let _writer = codex.next_turn();
    codex.rejects(&mut watch);
    codex.cli("end --session expiry");
    watch.prints();
    assert_eq!(codex.wrote("servers"), "init\n");
    assert_eq!(codex.reminders(), 0);
    assert_eq!(codex.count(Event::QueueFailed), 2);
}

/// A thread whose reminder may or may not have been queued, and what its
/// listener said of it.
fn uncertain() -> (Codex, String) {
    let codex = Codex::new(overlapping());
    codex.put("unknown");
    let said = codex.watch().fails();
    (codex, said)
}

#[test]
fn an_uncertain_queue_failure_says_how_to_read_and_nothing_private() {
    let (codex, said) = uncertain();
    assert!(said.contains("substate watch --now --session expiry"));
    assert!(!said.contains("private"), "{said}");
    assert!(codex.diagnostics().contains(&Event::QueueFailed));
    assert!(!codex.home.join("codex-test-thread").exists());
}

#[test]
fn an_uncertain_queue_failure_leaves_advice_for_an_explicit_read() {
    let (codex, _) = uncertain();
    assert!(codex.cli(EXPIRY).contains("ahead of you in line"));
}

#[test]
fn a_failed_codex_read_keeps_the_reminder_and_counts_only_the_retry() {
    let codex = reminded();
    let mut broken = codex.in_thread("watch --now --session expiry");
    Started::from(broken.env("SUBSTATE_FIXTURE", "invalid")).fails();
    let before = codex.count(Event::Consumed);
    assert!(codex.read().contains("ahead of you in line"));
    assert_eq!((before, codex.count(Event::Consumed)), (0, 1));
}

#[test]
fn rearming_while_a_reminder_is_unread_queues_no_other() {
    let codex = reminded();
    for _ in 0..6 {
        codex.watch().prints();
    }
    let queued = codex.wrote("queue");
    assert_eq!(codex.reminders(), 1);
    assert!(queued.contains("substate watch --now --session expiry"));
    assert!(!queued.contains("session.ts"));
}

#[test]
fn a_read_outside_the_thread_keeps_the_reminder_until_one_in_it() {
    let codex = reminded();
    let outside = codex.cli("watch --now --session expiry");
    codex.watch().prints();
    assert!(outside.contains("ahead of you in line"));
    assert_eq!(codex.reminders(), 1);
    assert_eq!(codex.read(), "");
}

#[test]
fn reading_in_the_thread_clears_the_reminder_for_the_next() {
    let codex = reminded();
    codex.read();
    codex.cli(ADVANCE);
    codex.cli("daemon restart");
    codex.watch().prints();
    assert_eq!(codex.reminders(), 2);
    assert!(codex.read_once().contains("resume"));
}

#[test]
fn watch_without_a_codex_cli_falls_back_to_exiting_on_advice() {
    let codex = Codex::new(overlapping());
    let ended = Started::from(codex.in_thread(EXPIRY).env("PATH", "")).finish();
    assert!(ended.err.contains("Codex reminders are unavailable"));
    assert!(ended.ok && ended.out.contains("ahead of you in line"));
    assert_eq!(codex.reminders(), 0);
}

/// Fails unless the help of this command has these words.
#[track_caller]
fn explains(command: &str, words: &[&str]) -> String {
    let help = Run::new().cli(&format!("help {command}"));
    for word in words {
        assert!(help.contains(word), "{word}: {help}");
    }
    help
}

#[test]
fn a_queue_is_one_run_command() {
    let help = explains(
        "run",
        &[
            "--queue <NAME>",
            "[CMD]...",
            "--clear <JOB>",
            "substate/queues/NAME",
        ],
    );
    for gone in [
        "run --local",
        "create-queue",
        "resolve-queue",
        "substate queues",
        "--personal",
    ] {
        assert!(!help.contains(gone), "{gone}");
    }
}

#[test]
fn a_queue_needs_its_name_its_limit_and_a_command() {
    all_fail(&[
        "run build -- /bin/true",
        "run --local build --limit 2 -- /bin/true",
        "run --queue build --",
        "run --queue build -- /bin/true",
        "run --queue build --limit 0 -- /bin/true",
        "run --queue build --limit 2",
        "run --queue build --clear bad",
        "queues",
        "create-queue build --limit 2",
        "resolve-queue build abababababababababababababababab --confirm-stopped",
    ]);
}

#[test]
fn a_queue_never_falls_back_to_local_execution() {
    let run = Run::new();
    let marker = run.user().join("started");
    let mut queued = run.command("run --queue deploy --limit 1 -- /usr/bin/touch");
    queued.arg(&marker).env_remove("SUBSTATE_FIXTURE");
    let said = Started::from(&mut queued).fails();
    assert!(said.contains("substate login"), "{said}");
    assert!(!marker.exists() && !run.socket().exists());
}

#[test]
fn a_watch_takes_keys_and_prefixes() {
    explains("watch", &["Usage: substate watch [OPTIONS] [KEY]..."]);
}

// Patterns take * and **; a trailing slash and ** mid-way do not.
#[test]
fn a_watch_refuses_bad_patterns_and_wait_is_no_longer_a_command() {
    all_fail(&[
        "wait --session login",
        "wait test/login --session login --json",
        "watch test/ --session login --json",
        "watch test/**/x --session login --json",
        "watch test// --session login",
    ]);
}

#[test]
fn a_key_is_set_to_one_value() {
    explains("set", &["Usage: substate set [OPTIONS] <KEY> <VALUE>"]);
}

/// Fails unless each of these flags is refused before anything starts.
#[track_caller]
fn flags_fail(line: &str, all: &[&[&str]]) {
    let run = Run::new();
    for flags in all {
        let ended = Started::from(run.command(line).args(*flags)).finish();
        assert!(!ended.ok, "{flags:?}");
    }
    assert!(!run.home.exists());
}

#[test]
fn set_commit_rejects_bad_ids_and_duplicates_before_daemon_start() {
    let (id, long) = ("a".repeat(40), "f".repeat(65));
    flags_fail(
        "set build/linux staged --session login",
        &[
            &["--commit"],
            &["--commit", ""],
            &["--commit", "main"],
            &["--commit", &long],
            &["--commit", &id, "--commit", &id],
            &["--commit", "deadbeef\n"],
        ],
    );
}

#[test]
fn reservation_commands_are_gone() {
    let gone = ["create-resource", "take", "release"];
    let help = Run::new().cli("--help");
    assert!(
        !gone
            .iter()
            .any(|verb| help.contains(&format!("substate {verb} ")))
    );
    all_fail(
        &gone
            .map(|verb| format!("{verb} sim --session login"))
            .each_ref()
            .map(String::as_str),
    );
}

#[test]
fn read_requires_a_session_and_one_key() {
    all_fail(&[
        "read",
        "read --session login",
        "read a b --session login",
        "keys a b --session login",
    ]);
    flags_fail("read --session login", &[&["bad\nkey"]]);
}

const LOCAL: &str = "login --local 8443 --cert missing.pem";

/// What this command fails with in a directory.
#[track_caller]
fn fails_in(dir: &Path, command: &mut Command) -> String {
    Started::from(command.current_dir(dir)).fails()
}

/// A directory to sign in from, a repository or not.
fn directory(run: &Run, repository: bool) -> PathBuf {
    let dir = run.user().join("repo");
    fs::create_dir(&dir).unwrap();
    if repository {
        worktrees::git(&dir, &["init", "-q"]);
    }
    dir
}

#[test]
fn login_is_listed_and_a_local_one_needs_its_certificate() {
    let run = Run::new();
    assert!(run.cli("--help").contains("substate login"));
    assert!(run.fails("login --local 8443").contains("--cert <FILE>"));
}

#[test]
fn login_outside_a_worktree_says_so_without_the_path() {
    let run = Run::new();
    let dir = directory(&run, false);
    let said = fails_in(&dir, run.command(LOCAL).env_remove("SUBSTATE_FIXTURE"));
    assert!(said.contains("Git worktree") && said.contains("git status"));
    assert!(!said.contains(dir.to_str().unwrap()));
}

#[test]
fn login_reads_the_certificate_before_it_contacts_a_service() {
    let run = Run::new();
    let dir = directory(&run, true);
    let said = fails_in(&dir, run.command(LOCAL).env_remove("SUBSTATE_FIXTURE"));
    assert!(said.contains("certificate"), "{said}");
    assert!(none_exist(&run.home, &["paired.json", "daemon.sock"]));
}

#[test]
fn login_never_uses_or_shows_what_a_home_already_holds() {
    let run = with_home(0o700);
    let (dir, token) = (directory(&run, true), run.home.join("token"));
    fs::write(&token, "operator-grant").unwrap();
    let said = fails_in(&dir, run.command(LOCAL).env_remove("SUBSTATE_FIXTURE"));
    assert!(said.contains("fresh private") && !said.contains("operator-grant"));
    assert!(fs::read_to_string(token).unwrap() == "operator-grant");
    assert!(none_exist(&run.home, &["paired.json", "daemon.sock"]));
}

#[test]
fn first_start_without_credentials_points_to_login_and_leaves_no_daemon() {
    let run = Run::new();
    let said = fails_in(run.user(), &mut run.plain("start --session first"));
    let left = ["daemon.sock", "live.json", "paired.json"];
    assert!(said.contains("substate login"), "{said}");
    assert!(none_exist(&run.default_home(), &left));
}

#[test]
fn explicit_home_overrides_the_default_without_touching_a_neighbour() {
    let run = Run::new();
    let keep = run.default_home().join("keep");
    fs::create_dir(run.default_home()).unwrap();
    fs::write(&keep, "unchanged").unwrap();
    run.cli("start --session login");
    assert_eq!(fs::read_dir(run.default_home()).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(keep).unwrap(), "unchanged");
    assert!(run.socket().exists());
}

#[test]
fn login_creates_a_private_default_home_without_configuring_tools_or_starting_work() {
    let run = Run::new();
    let said = fails_in(&directory(&run, true), &mut run.plain(LOCAL));
    let (home, tools) = (run.default_home(), [".agents", ".codex", ".claude"]);
    assert!(said.contains("certificate"), "{said}");
    assert_eq!(mode(&home), 0o700);
    assert!(none_exist(
        &home,
        &["daemon.sock", "paired.json", "live.json"]
    ));
    assert!(none_exist(run.user(), &tools));
}

const INSTALL: &str = "skills install";
const UNINSTALL: &str = "skills uninstall";
const GUIDE: &[u8] = include_bytes!("../SKILL.md");

/// Where a tool's folder holds the guide.
fn guide(tool: &Path) -> PathBuf {
    tool.join("skills/substate-before-coding/SKILL.md")
}

/// One whose user has set up these tools.
fn with_tools(tools: &[&str]) -> Run {
    let run = Run::new();
    for tool in tools {
        fs::create_dir(run.user().join(tool)).unwrap();
    }
    run
}

fn put(file: &Path, text: &[u8]) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

#[test]
fn skills_are_installed_by_a_command_of_their_own() {
    explains("skills", &["install"]);
    all_fail(&["skills install extra"]);
}

#[test]
fn skills_leave_a_user_with_no_tool_as_they_were() {
    let run = Run::new();
    let said = run.cli(INSTALL);
    run.cli(UNINSTALL);
    assert!(said.contains("not detected"), "{said}");
    assert_eq!(fs::read_dir(run.user()).unwrap().count(), 0);
}

#[test]
fn skills_skip_the_tools_a_user_has_not_set_up() {
    let run = with_tools(&[".claude"]);
    run.cli(INSTALL);
    assert!(guide(&run.user().join(".claude")).is_file());
    assert!(!run.user().join(".agents").exists());
    assert!(!run.home.exists());
}

#[test]
fn skills_give_every_tool_the_embedded_guide() {
    let run = with_tools(&[".codex", ".claude"]);
    run.cli(INSTALL);
    for tool in [".agents", ".claude"] {
        let path = guide(&run.user().join(tool));
        assert!(fs::read(&path).unwrap() == GUIDE);
        assert_eq!(mode(&path), 0o600);
    }
}

#[test]
fn installing_skills_twice_says_they_are_there() {
    let run = with_tools(&[".claude"]);
    run.cli(INSTALL);
    assert!(run.cli(INSTALL).contains("already installed"));
}

#[test]
fn uninstalling_skills_leaves_neighbouring_files_alone() {
    let run = with_tools(&[".codex", ".claude"]);
    run.cli(INSTALL);
    let [codex, claude] = [".agents", ".claude"].map(|tool| guide(&run.user().join(tool)));
    fs::write(claude.with_file_name("keep"), "mine").unwrap();
    // The tool has gone, and its guide goes all the same. Twice is as once.
    fs::remove_dir(run.user().join(".codex")).unwrap();
    let _ = [UNINSTALL; 2].map(|line| run.cli(line));
    assert!(!codex.parent().unwrap().exists() && !claude.exists());
    assert_eq!(fs::read(claude.with_file_name("keep")).unwrap(), b"mine");
}

/// One with this guide under the name it had in earlier releases: its
/// place, and that of the name it has now.
fn formerly(text: &[u8]) -> (Run, PathBuf, PathBuf) {
    let run = with_tools(&[".claude"]);
    let claude = run.user().join(".claude");
    let former = claude.join("skills/substate/SKILL.md");
    put(&former, text);
    (run, former, guide(&claude))
}

#[test]
fn installing_skills_replaces_the_former_name() {
    let (run, former, named) = formerly(GUIDE);
    let said = run.cli(INSTALL);
    assert!(said.contains("now named substate-before-coding"), "{said}");
    assert!(!former.parent().unwrap().exists());
    assert!(fs::read(named).unwrap() == GUIDE);
}

#[test]
fn uninstalling_skills_takes_a_releases_guide_from_both_names() {
    let (run, former, named) = formerly(GUIDE);
    put(&named, GUIDE);
    run.cli(UNINSTALL);
    assert!(!former.parent().unwrap().exists());
    assert!(!named.parent().unwrap().exists());
}

#[test]
fn an_edited_guide_under_the_former_name_is_kept() {
    let (run, former, named) = formerly(b"mine");
    for action in [INSTALL, UNINSTALL] {
        let said = run.fails(action);
        assert!(said.contains("skills/substate: ") && said.contains("unchanged"));
        assert_eq!(fs::read(&former).unwrap(), b"mine");
        assert!(!named.parent().unwrap().exists());
    }
}

/// A command for a user who keeps their tools elsewhere.
fn overridden(run: &Run, line: &str) -> Started {
    Started::from(
        run.command(line)
            .env("CLAUDE_CONFIG_DIR", run.user().join("custom"))
            .env("CODEX_HOME", run.user().join("agent")),
    )
}

#[test]
fn skills_respect_config_overrides() {
    let run = with_tools(&["custom", "agent"]);
    overridden(&run, INSTALL).prints();
    let installed = ["custom", ".agents"].map(|tool| guide(&run.user().join(tool)));
    assert!(installed.iter().all(|path| path.is_file()));
    assert!(none_exist(run.user(), &[".claude", ".codex"]));
}

#[test]
fn skills_never_replace_a_users_edits() {
    let run = with_tools(&["custom", "agent"]);
    let file = guide(&run.user().join("custom"));
    let edited = [b"!", &GUIDE[1..]].concat();
    put(&file, &edited);
    for action in [INSTALL, UNINSTALL] {
        let said = overridden(&run, action).fails();
        assert!(said.contains("unchanged"), "{said}");
        assert!(fs::read(&file).unwrap() == edited);
    }
}

/// Users whose folder for a tool leads elsewhere, and that place. Claude
/// Code's is named with a trailing slash.
fn redirected() -> [(Run, PathBuf); 2] {
    [".agents", "claude-override"].map(|root| {
        let run = with_tools(&["other"]);
        if root == ".agents" {
            fs::create_dir(run.user().join(".codex")).unwrap();
        }
        let other = run.user().join("other");
        symlink(&other, run.user().join(root)).unwrap();
        (run, other)
    })
}

#[track_caller]
fn refuses_the_link(run: &Run, line: &str) {
    let root = run.user().join("claude-override/");
    let said = Started::from(run.command(line).env("CLAUDE_CONFIG_DIR", root)).fails();
    assert!(said.contains("non-symlink"), "{said}");
}

#[test]
fn skills_are_not_installed_through_a_link() {
    for (run, other) in redirected() {
        refuses_the_link(&run, INSTALL);
        assert_eq!(fs::read_dir(other).unwrap().count(), 0);
    }
}

#[test]
fn skills_are_not_uninstalled_through_a_link() {
    for (run, other) in redirected() {
        put(&guide(&other), GUIDE);
        refuses_the_link(&run, UNINSTALL);
        assert!(fs::read(guide(&other)).unwrap() == GUIDE);
    }
}

#[test]
fn skills_reject_ambiguous_destinations_before_writing_either_guide() {
    let run = with_tools(&[".codex"]);
    for var in ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
        let said = fails_in(run.user(), run.command(INSTALL).env(var, "."));
        assert!(said.contains("absolute"), "{said}");
        assert_eq!(fs::read_dir(run.user()).unwrap().count(), 1);
    }
}

#[test]
fn start_takes_optional_personal_labels() {
    explains("start", &["--title <TEXT>", "--repository-name <LABEL>"]);
}

#[test]
fn start_rejects_bad_labels_before_a_daemon_starts() {
    flags_fail(
        "start --session login",
        &[
            &["--title"],
            &["--title", "first", "--title", "second"],
            &["--session", "billing"],
            &["--title", "x\ny"],
            &["--title", "  "],
            &["--repository-name", "https://example.test/x/y"],
            &["--repository-name", "../other"],
            &["--repository-name", "first", "--repository-name", "second"],
            &["--unknown", "value"],
        ],
    );
}

#[test]
fn labels_go_in_any_order_are_cleared_and_stay_out_of_diagnostics() {
    let run = Run::new();
    let start = |flags: &[&str]| Started::from(run.command("start").args(flags)).prints();
    let session = ["--session", "login"];
    let named = ["--repository-name", "owner/project"];
    start(&[&["--title", "Fix login 🔑"], &session[..], &named].concat());
    start(&[&["--repository-name", "", "--title", ""], &session[..]].concat());
    assert!(run.cli(STATUS).contains("active=1"));
    assert!(!run.cli("daemon diagnostics").contains("Fix login"));
}

/// A fake daemon with no pairing or network, and the socket its counts
/// arrive on: the separate completion frame can be inspected even when
/// the real command contains private labels.
struct Fake {
    home: tempfile::TempDir,
    socket: UnixListener,
    usage: UnixDatagram,
}

impl Fake {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket = UnixListener::bind(home.path().join("daemon.sock")).unwrap();
        socket.set_nonblocking(true).unwrap();
        let usage = UnixDatagram::bind(home.path().join("usage.sock")).unwrap();
        usage.set_nonblocking(true).unwrap();
        Self {
            home,
            socket,
            usage,
        }
    }

    fn command(&self, verb: &str) -> Command {
        let mut cmd = Command::new(cli_path());
        // Cargo runs tests in a Git checkout, where start asks before it
        // connects.
        cmd.current_dir(self.home.path())
            .env_clear()
            .env("SUBSTATE_HOME", self.home.path())
            .args([verb, "--session", "private"])
            .stderr(Stdio::piped());
        cmd
    }

    /// Answers the one request a command makes, and gives that back.
    #[track_caller]
    fn answers(&self, command: &mut Command, success: bool) -> Value {
        let child = Started::from(command);
        let mut accepted = None;
        eventually(|| {
            accepted = self.socket.accept().ok();
            accepted.as_ref().map(|_| ()).ok_or("never asked".into())
        });
        let (mut stream, _) = accepted.unwrap();
        stream.set_nonblocking(false).unwrap();
        let mut frame = String::new();
        BufReader::new(&mut stream).read_line(&mut frame).unwrap();
        let reply = if success {
            json!("Done")
        } else {
            json!({"Error":"private message"})
        };
        writeln!(stream, "{reply}").unwrap();
        assert_eq!(child.finish().ok, success);
        serde_json::from_str::<Value>(&frame).unwrap()["Session"].take()
    }

    /// The next count a command sent, if any did.
    fn counted(&self) -> Option<Value> {
        let mut buf = [0; 256];
        match self.usage.recv(&mut buf) {
            Ok(n) => Some(serde_json::from_slice(&buf[..n]).unwrap()),
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::WouldBlock);
                None
            }
        }
    }
}

/// The title and the line that a session of Claude Code's desktop app sends
/// as it starts, where one with the ID `s-1` has a title there.
fn titled(fake: &Fake, id: &str) -> [Value; 2] {
    let config = tempfile::tempdir().unwrap();
    let record = json!({"type":"custom-title","customTitle":"Fix sign-in","sessionId":"s-1"});
    let file = format!("{}\n{record}\n", json!({"type":"user","message":"private"}));
    let transcript = config.path().join("projects/elsewhere/s-1.jsonl");
    put(&transcript, file.as_bytes());
    let mut start = fake.command("start");
    start
        .args(["--doing", " Fix  the\ntest "])
        .env("CLAUDE_CONFIG_DIR", config.path())
        .env("CLAUDE_CODE_SESSION_ID", id)
        .env("CLAUDE_CODE_ENTRYPOINT", "claude-desktop");
    let mut sent = fake.answers(&mut start, true);
    assert!(!sent.to_string().contains("private message"));
    assert_eq!(sent["surface"], "app");
    ["title", "doing"].map(|name| sent[name].take())
}

#[test]
fn a_session_takes_its_title_from_its_own_claude_code_transcript() {
    let (fake, doing) = (Fake::new(), json!("Fix the test"));
    for (id, title) in [
        ("s-1", json!("Fix sign-in")),
        ("s-2", Value::Null),
        ("../elsewhere/s-1", Value::Null),
    ] {
        assert_eq!(titled(&fake, id), [title, doing.clone()]);
    }
}

#[test]
fn a_session_sends_neither_title_nor_line_once_titles_are_off() {
    let fake = Fake::new();
    fs::write(fake.home.path().join("titles"), "off\n").unwrap();
    assert_eq!(titled(&fake, "s-1"), ["", ""]);
}

#[test]
fn a_session_says_that_it_needs_its_person() {
    for (flag, needs) in [("--doing", false), ("--needs-you", true)] {
        let fake = Fake::new();
        let sent = fake.answers(fake.command("start").args([flag, "Choose a colour"]), true);
        assert_eq!(
            [&sent["doing"], &sent["needs_you"]],
            [&json!("Choose a colour"), &json!(needs)]
        );
    }
}

/// The count a start sends, and that it sends no other.
fn start_counted(fake: &Fake, success: bool) -> Value {
    // With a line of its own, start asks for no old one after.
    let mut start = fake.command("start");
    start.args(["--title", "secret", "--doing", "secret"]);
    fake.answers(&mut start, success);
    let sent = fake.counted().unwrap();
    assert_eq!(fake.counted(), None);
    let again = fake.socket.accept().unwrap_err();
    assert_eq!(again.kind(), ErrorKind::WouldBlock);
    sent
}

#[test]
fn a_command_is_counted_by_its_name_and_how_it_went() {
    for success in [true, false] {
        let mut sent = start_counted(&Fake::new(), success);
        let install = sent.as_object_mut().unwrap().remove("install").unwrap();
        assert_eq!(sent, json!({"command":"start","success":success}));
        assert_eq!(install.as_array().unwrap().len(), 16);
    }
}

#[test]
fn a_home_sends_one_install_value_and_keeps_it_private() {
    let fake = Fake::new();
    let installs = [true, true].map(|ok| start_counted(&fake, ok)["install"].take());
    let kept = fake.home.path().join("analytics-id");
    assert_eq!(installs[0], installs[1]);
    assert_eq!((fs::read(&kept).unwrap().len(), mode(&kept)), (16, 0o600));
}

#[test]
fn the_invoking_shell_can_turn_counts_off() {
    let (fake, doing) = (Fake::new(), ["--doing", "secret"]);
    let mut start = fake.command("start");
    fake.answers(start.args(doing).env("SUBSTATE_ANALYTICS", "0"), true);
    assert_eq!(fake.counted(), None);
}

#[test]
fn a_read_is_not_counted() {
    let fake = Fake::new();
    fake.answers(&mut fake.command("keys"), true);
    assert_eq!(fake.counted(), None);
    assert!(!fake.home.path().join("analytics-id").exists());
}

/// A session in a tracked repository, which said what it is doing.
struct Doing {
    run: Run,
    repo: Repo,
}

impl Doing {
    fn new() -> Self {
        let doing = Self {
            run: Run::new(),
            repo: Repo::new(),
        };
        doing.cli("track", &[]);
        doing.cli("start", &[]);
        doing.says("Fix the test");
        doing
    }

    /// What a command says beside its output.
    #[track_caller]
    fn cli(&self, line: &str, more: &[&str]) -> String {
        let mut cmd = self.run.command(line);
        cmd.env_remove("SUBSTATE_FIXTURE")
            .current_dir(&self.repo.main);
        let ended = Started::from(cmd.args(more)).finish();
        assert!(ended.ok, "{line}: {}", ended.err);
        ended.err
    }

    fn says(&self, line: &str) {
        self.cli("start --session fix", &["--doing", line]);
    }

    /// What the next command says of an old line.
    fn told(&self) -> Option<String> {
        let said = self.cli("keys --session fix", &[]);
        let mut lines = said.lines().map(str::to_owned);
        lines.find(|line| line.contains("You said"))
    }

    /// A new branch, once it has made the line old.
    fn switches(&self) {
        worktrees::git(&self.repo.main, &["switch", "-qc", "next"]);
        eventually(|| self.told().map(|_| ()).ok_or("never said to be old".into()));
    }
}

impl Drop for Doing {
    fn drop(&mut self) {
        let mut stop = self.run.command("daemon stop");
        stop.env_remove("SUBSTATE_FIXTURE");
        let _ = stop.current_dir(&self.repo.main).output();
    }
}

#[test]
fn a_command_says_nothing_of_a_line_that_is_still_true() {
    assert_eq!(Doing::new().told(), None);
}

#[test]
fn a_command_says_that_what_the_session_is_doing_is_old() {
    let doing = Doing::new();
    doing.switches();
    let says = "You said \"Fix the test\" before your last wake or branch.";
    assert!(doing.told().unwrap().contains(says));
}

#[test]
fn a_new_line_is_no_longer_old() {
    let doing = Doing::new();
    doing.switches();
    doing.says("Land it");
    assert_eq!(doing.told(), None);
}

/// Pairs a home with a repository, as signing in does.
fn grant(home: &Path, repo: &Repo) {
    let path = home.join("paired.json");
    let (_, repository) = substate_observation::discover(&repo.main).unwrap();
    let data = json!({"repository":repository,"token":"fake","endpoint":"Hosted"});
    fs::write(&path, data.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A user paired with one repository.
fn paired() -> (Run, Repo) {
    let (run, repo) = (Run::new(), Repo::new());
    assert!(fails_in(&repo.main, &mut run.plain(LOCAL)).contains("certificate"));
    grant(&run.default_home(), &repo);
    (run, repo)
}

/// Another repository that the user began to pair, and its own home.
fn second(run: &Run) -> (Repo, PathBuf) {
    let repo = Repo::new();
    worktrees::git(&repo.linked, &["checkout", "-q", "--detach", &repo.base]);
    assert!(fails_in(&repo.main, &mut run.plain(LOCAL)).contains("certificate"));
    let mut homes = fs::read_dir(run.default_home()).unwrap();
    let home = homes.find_map(|entry| Some(entry.unwrap().path()).filter(|path| path.is_dir()));
    (repo, home.unwrap())
}

#[test]
fn a_linked_worktree_belongs_to_its_repositorys_pairing() {
    let (run, first) = paired();
    let said = fails_in(&first.linked, &mut run.plain(LOCAL));
    assert!(said.contains("fresh private"), "{said}");
}

#[test]
fn a_repository_with_no_pairing_is_pointed_to_login() {
    let (run, _first) = paired();
    let said = fails_in(&Repo::new().main, &mut run.plain("report"));
    assert!(said.contains("substate login"), "{said}");
}

#[test]
fn a_second_repository_gets_a_private_home_and_leaves_the_first() {
    let (run, _first) = paired();
    let pairing = run.default_home().join("paired.json");
    let before = fs::read(&pairing).unwrap();
    let (repo, home) = second(&run);
    grant(&home, &repo);
    assert!(fails_in(&repo.linked, &mut run.plain(LOCAL)).contains("fresh private"));
    assert_eq!(mode(&home), 0o700);
    assert!(fs::read(pairing).unwrap() == before);
}

#[test]
fn a_misplaced_credential_never_selects_the_wrong_workspace() {
    let (run, first) = paired();
    let (repo, home) = second(&run);
    grant(&home, &first);
    let said = fails_in(&repo.linked, &mut run.plain(LOCAL));
    assert!(said.contains("another repository"), "{said}");
}

/// A repository whose script sets two keys, one of them to its own
/// standard input.
fn publisher() -> Repo {
    let repo = Repo::new();
    let script = b"substate set deploy/web ready\nsubstate set checks/api -\n";
    put(&repo.main.join("ci/report.sh"), script);
    worktrees::git(&repo.main, &["add", "ci"]);
    worktrees::git(&repo.main, &["commit", "-m", "publishers"]);
    repo
}

/// The plan discovery gives, with this on its standard input.
fn discovers(repo: &Repo, mode: &str, input: &[u8]) -> Value {
    let run = Run::new();
    let mut command = run.command(&format!("discover {mode} --json"));
    command.current_dir(&repo.main).stdin(Stdio::piped());
    let mut child = Started::from(&mut command);
    // A mode that reads nothing may exit before this is written.
    let _ = child.0.stdin.take().unwrap().write_all(input);
    serde_json::from_str::<Value>(&child.prints()).unwrap()["plan"].take()
}

#[test]
fn proposing_reports_leaves_standard_input_alone() {
    let plan = discovers(&publisher(), "--propose", br#"{"from":"stdin"}"#);
    let reports = plan["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1, "{plan}");
    assert_eq!(reports[0]["key"], "deploy/web");
}

#[test]
fn reviewing_reads_its_plan_from_standard_input() {
    let repo = publisher();
    let plan = discovers(&repo, "--propose", b"");
    let reviewed = discovers(&repo, "--review", plan.to_string().as_bytes());
    assert_eq!(reviewed, plan);
}

#[test]
fn help_lists_the_core_commands() {
    let run = Run::new();
    let help = run.cli("--help");
    assert_eq!(help, run.cli(""), "bare substate prints help");
    for core in ["  watch ", "  set ", "  run ", "substate login"] {
        assert!(help.contains(core), "{core}");
    }
}

#[test]
fn all_help_lists_the_rest() {
    let run = Run::new();
    let (help, all) = (run.cli("--help"), run.cli("help --all"));
    for more in ["  discover ", "  watch-file ", "  fixture "] {
        assert!(!help.contains(more) && all.contains(more), "{more}");
    }
}

#[test]
fn a_mistyped_command_is_told_the_nearest() {
    assert!(Run::new().fails("wtach").contains("'watch'"));
}

#[test]
fn help_in_colour_paints_the_command_lists() {
    let run = Run::new();
    let help = run.cli("--color always --help");
    assert_eq!(
        help,
        run.cli("--color always"),
        "bare substate paints alike"
    );
    assert!(help.contains("\x1b[1mUsage:\x1b[0m"), "{help:?}");
    assert!(help.contains("\x1b[1mSet up:\x1b[0m\n  \x1b[36mtrack\x1b[0m  "));
    assert!(
        run.cli("--color always help --all")
            .contains("\x1b[1mMore:\x1b[0m\n  \x1b[36m")
    );
}

#[test]
fn a_commands_own_help_keeps_claps_styles() {
    let run = Run::new();
    assert!(
        run.cli("--color always help set")
            .contains("\x1b[1mUsage:\x1b[0m")
    );
    assert!(!run.cli("help set").contains('\x1b'));
}
