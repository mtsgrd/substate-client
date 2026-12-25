//! Exercise the real binary and private Unix socket in isolated directories.
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};
use substate_protocol::diagnostics::{Diagnostic, Event, Mode};

const ADVANCE: [&str; 2] = ["fixture", "advance"];
const STATUS: [&str; 2] = ["daemon", "status"];

// Resolve Bazel's runfile or the source build's binary before changing cwd.
fn cli_path() -> PathBuf {
    let path = std::env::var("SUBSTATE_CLI")
        .or_else(|_| std::env::var("CARGO_BIN_EXE_substate"))
        .ok()
        .or_else(|| option_env!("CARGO_BIN_EXE_substate").map(str::to_owned))
        .expect("missing Substate test binary");
    std::path::absolute(path).unwrap()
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

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(cli_path());
        cmd.env("HOME", self.parent.path())
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("SUBSTATE_FIXTURE", "login")
            .env("SUBSTATE_HOME", &self.home)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    fn start(&self, args: &[&str]) -> Child {
        self.command(args).spawn().unwrap()
    }

    fn cli(&self, args: &[&str]) -> String {
        success(finish(self.start(args)))
    }

    fn until(&self, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = self.cli(&STATUS);
            if status.contains(expected) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected {expected}, got {status}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn daemon_pid(&self) -> String {
        let status = self.cli(&STATUS);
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

    // Wait for a daemon other than `killed` to report `expected`.
    fn until_restarted(&self, killed: &str, expected: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // The killed one can take this connection and never answer it.
            let output = finish(self.start(&STATUS));
            let status = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
            if status.contains(expected) && !status.contains(&format!("pid={killed} ")) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected {expected} after {killed}, got {status}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // Wait for the daemon's socket to stop answering, without the lock.
    fn until_gone(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while UnixStream::connect(self.home.join("daemon.sock")).is_ok() {
            assert!(Instant::now() < deadline, "the daemon outlived its kill");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn diagnostics(&self) -> Vec<Event> {
        self.cli(&["daemon", "diagnostics"])
            .lines()
            .map(|line| {
                let diagnostic: Diagnostic = serde_json::from_str(line).unwrap();
                assert_eq!(diagnostic.mode, Mode::Fixture);
                diagnostic.event
            })
            .collect()
    }

    fn collision(&self) {
        for name in ["login", "billing", "expiry"] {
            self.cli(&["start", "--session", name]);
            self.cli(&ADVANCE);
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.home.join("daemon.sock").exists() {
            let _ = self.command(&["daemon", "stop"]).output();
        }
    }
}

// Not the kill command: CI's sandbox has none on its PATH.
fn kill(pid: &str) {
    let pid = rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::KILL).unwrap();
}

fn stop(child: &mut Child) {
    child.kill().unwrap();
    child.wait().unwrap();
}

// The child runs on for longer than a daemon takes to start or fail to.
fn stays(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        assert!(child.try_wait().unwrap().is_none(), "the listener ended");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn finish(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("CLI timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn concurrent_cold_start_has_one_private_daemon() {
    let run = Run::new();
    let children: Vec<_> = (0..12)
        .map(|_| run.start(&["start", "--session", "login"]))
        .collect();
    for child in children {
        success(finish(child));
    }
    let status = run.cli(&STATUS);
    assert!(status.contains("active=1 waits=0 step=0"));
    assert_eq!(run.diagnostics(), [Event::DaemonStart, Event::WatchStart]);
    for (name, mode) in [("", 0o700), ("daemon.sock", 0o600), ("login.json", 0o600)] {
        let meta = fs::symlink_metadata(run.home.join(name)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, mode);
    }
    assert!(
        run.home
            .join("daemon.sock")
            .metadata()
            .unwrap()
            .file_type()
            .is_socket()
    );
    assert!(!finish(run.start(&["--serve"])).status.success());
    assert_eq!(run.cli(&STATUS), status);
    run.cli(&["daemon", "stop"]);
    assert_eq!(run.cli(&STATUS), "stopped\n");
    assert!(!run.home.join("daemon.sock").exists());
}

#[test]
fn disconnecting_before_sending_a_request_keeps_the_daemon_alive() {
    let run = Run::new();
    run.cli(&["start", "--session", "login"]);
    let before = run.cli(&STATUS);
    let socket = run.home.join("daemon.sock");
    for _ in 0..16 {
        drop(UnixStream::connect(&socket).unwrap());
    }
    assert_eq!(run.cli(&STATUS), before);
}

#[test]
fn refuses_permissive_or_symlinked_home_and_preserves_a_non_socket() {
    let run = Run::new();
    fs::create_dir(&run.home).unwrap();
    fs::set_permissions(&run.home, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!finish(run.start(&STATUS)).status.success());
    fs::set_permissions(&run.home, fs::Permissions::from_mode(0o700)).unwrap();
    let link = run.home.join("link");
    symlink(&run.home, &link).unwrap();
    assert!(
        !run.command(&STATUS)
            .env("SUBSTATE_HOME", link)
            .output()
            .unwrap()
            .status
            .success()
    );
    let path = run.home.join("daemon.sock");
    fs::write(&path, "retain").unwrap();
    assert!(
        !finish(run.start(&["start", "--session", "login"]))
            .status
            .success()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "retain");
}

#[test]
fn observation_outlives_the_wait_and_a_second_session_sees_the_edit() {
    let run = Run::new();
    let mut login = run.start(&["watch", "--session", "login"]);
    run.until("active=1 waits=1");
    run.cli(&ADVANCE);
    for id in ["billing", "expiry"] {
        run.cli(&["start", "--session", id]);
        run.cli(&ADVANCE);
    }
    // Going first doesn't wake login: its wait goes on until stopped.
    run.until("active=3 waits=1");
    stop(&mut login);
    run.until("active=3 waits=0");
    assert!(
        run.cli(&["watch", "--session", "expiry"])
            .contains("ahead of you in line")
    );
    let expiry = run.start(&["watch", "--session", "expiry"]);
    run.until("active=3 waits=1");
    run.cli(&ADVANCE);
    let output = success(finish(expiry));
    assert!(output.contains("resume"));
    assert_eq!(output.lines().count(), 1);
    assert!(
        !fs::read_to_string(run.home.join("login.json"))
            .unwrap()
            .contains("src/")
    );
    assert_eq!(
        run.diagnostics()
            .iter()
            .filter(|&&e| e == Event::Changed)
            .count(),
        4
    );
}

#[test]
fn a_followed_watch_prints_each_wake_and_listens_on_until_taken_over() {
    let run = Run::new();
    run.collision();
    let mut follow = run.start(&[
        "watch",
        "--follow",
        "--session",
        "login",
        "--session",
        "expiry",
    ]);
    let (lines, read) = std::sync::mpsc::channel();
    let stdout = follow.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)) {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let wait_for = |text: &str| loop {
        let line = read.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!line.contains("This watch has ended"), "{line}");
        if line.contains(text) {
            break;
        }
    };
    wait_for("ahead of you in line");
    // Still listening: the next wake comes from the same process.
    run.until("active=3 waits=2");
    assert!(follow.try_wait().unwrap().is_none());
    run.cli(&ADVANCE);
    wait_for("resume");
    run.until("active=3 waits=2");
    // A newer listener for both sessions ends it.
    let mut newer = run.start(&["watch", "--session", "login", "--session", "expiry"]);
    wait_for("A newer listener now waits for");
    assert!(finish(follow).status.success());
    stop(&mut newer);
}

#[test]
fn one_watch_listens_for_several_sessions_and_ends_with_the_first_wake() {
    let run = Run::new();
    run.collision();
    let both = ["watch", "--session", "login", "--session", "expiry"];
    let output = run.command(&both).output().unwrap();
    let text = success(output.clone());
    assert!(text.contains("ahead of you in line"), "{text}");
    // Each wake says which of the sessions it is for.
    let head = text.lines().next().unwrap();
    assert!(
        head.starts_with("For ")
            && (head.contains("session login") || head.contains("session expiry")),
        "{text}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("substate watch --session login --session expiry")
    );
    let watch = run.start(&both);
    run.until("active=3 waits=2");
    run.cli(&ADVANCE);
    assert!(success(finish(watch)).contains("resume"));
    // Leaving ends the other session's wait too.
    run.until("active=3 waits=0");
    assert!(
        !run.command(&[
            "watch",
            "--session",
            "login",
            "--session",
            "expiry",
            "--json"
        ])
        .output()
        .unwrap()
        .status
        .success()
    );
}

#[test]
fn a_listener_for_several_sessions_keeps_those_no_newer_one_took() {
    let run = Run::new();
    run.collision();
    let both = ["watch", "--session", "login", "--session", "expiry"];
    // The overlap wakes the first listener at once; the next one waits.
    run.cli(&both);
    let mut older = run.start(&both);
    run.until("active=3 waits=2");
    let mut newer = run.start(&["watch", "--session", "login"]);
    run.until("active=3 waits=2");
    // Had it stopped when login was taken, it would name login alone below.
    // The two can take over in either order: neither changes the count.
    assert!(
        older.try_wait().unwrap().is_none(),
        "the older listener still waits for expiry"
    );
    let mut last = run.start(&["watch", "--session", "expiry"]);
    let ended = finish(older);
    assert!(ended.status.success());
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(
        ["login, expiry", "expiry, login"]
            .iter()
            .any(|taken| said.contains(&format!(
                "A newer listener now waits for {taken}. Don't rearm this one."
            ))),
        "{said}"
    );
    for child in [&mut newer, &mut last] {
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn cancelled_wait_keeps_observation_until_explicit_end() {
    let run = Run::new();
    let older = run.start(&["watch", "--session", "login"]);
    run.until("waits=1");
    // A newer listener takes over, and the older one says so and that it
    // isn't to be rearmed.
    let mut child = run.start(&["watch", "--session", "login"]);
    let replaced = finish(older);
    assert!(replaced.status.success());
    let said = String::from_utf8_lossy(&replaced.stderr);
    assert!(
        said.contains("A newer listener now waits for login. Don't rearm this one."),
        "{said}"
    );
    assert!(!said.contains("rearm it"), "{said}");
    run.until("waits=1");
    child.kill().unwrap();
    child.wait().unwrap();
    run.until("active=1 waits=0");
    run.cli(&ADVANCE);
    let wait = run.start(&["watch", "--session", "login"]);
    run.until("waits=1");
    run.cli(&["end", "--session", "login"]);
    // Its listener ends as asked, not as if something broke.
    let ended = finish(wait);
    assert!(ended.status.success());
    let said = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(said.trim_end(), "Ended: login. Don't rearm this one.");
    run.until("active=0 waits=0");
}

#[test]
fn ending_one_session_leaves_its_listener_waiting_for_the_others() {
    let run = Run::new();
    run.collision();
    let both = ["watch", "--session", "login", "--session", "expiry"];
    // The overlap wakes the first listener at once; the next one waits.
    run.cli(&both);
    let mut watch = run.start(&both);
    run.until("active=3 waits=2");
    run.cli(&["end", "--session", "login"]);
    run.until("active=2 waits=1");
    assert!(watch.try_wait().unwrap().is_none());
    run.cli(&["end", "--session", "expiry"]);
    let ended = finish(watch);
    assert!(ended.status.success());
    let said = String::from_utf8_lossy(&ended.stderr);
    assert!(said.contains("Ended: login, expiry. Don't rearm"), "{said}");
}

#[test]
fn crash_recovers_stale_socket_and_only_unconfirmed_output() {
    let run = Run::new();
    // Own the process we crash. All other tests let the CLI start it.
    let mut daemon = run.start(&["--serve"]);
    run.until("running");
    run.collision();
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader); // guarantee a broken pipe before the CLI can print
    let pending = run
        .command(&["watch", "--session", "expiry"])
        .stdout(std::os::fd::OwnedFd::from(writer))
        .spawn()
        .unwrap();
    assert!(!finish(pending).status.success());
    run.until("waits=0");
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    assert!(run.home.join("daemon.sock").exists());

    let replay = run.cli(&["watch", "--session", "expiry"]);
    assert!(replay.contains("Replaying") && replay.contains("ahead of you in line"));
    assert!(run.diagnostics().contains(&Event::Recovered));
    run.cli(&ADVANCE);
    run.cli(&["daemon", "restart"]);
    let resume = run.cli(&["watch", "--session", "expiry"]);
    assert!(resume.contains("resume"));
    assert_eq!(resume.lines().count(), 1);
    let login = run.start(&["watch", "--session", "login"]);
    run.until("waits=1");
    run.cli(&["daemon", "stop"]);
    assert!(!finish(login).status.success());
}

#[test]
fn a_listener_starts_a_killed_daemon_again_and_still_wakes() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let watch = run.start(&["watch", "--session", "expiry"]);
    run.until("waits=1");
    let killed = run.kill_daemon();
    run.until_restarted(&killed, "waits=1");
    run.collision();
    assert!(success(finish(watch)).contains("ahead of you in line"));
}

// On Linux a killed daemon's socket and lock can outlast its connections.
#[test]
fn a_listener_waits_for_a_killed_daemon_to_go() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let mut watch = run.start(&["watch", "--session", "expiry"]);
    run.until("waits=1");
    // Hold the listener back while the test takes the killed one's place.
    let lock = |name| {
        let file = fs::File::open(run.home.join(name)).unwrap();
        file.lock().unwrap();
        file
    };
    let pid = run.daemon_pid();
    let startup = lock("startup.lock");
    kill(&pid);
    run.until_gone();
    let owner = lock("daemon.lock");
    let socket = run.home.join("daemon.sock");
    fs::remove_file(&socket).unwrap();
    let going = UnixListener::bind(&socket).unwrap();
    drop(startup);
    drop(going.accept().unwrap());
    drop(going);
    stays(&mut watch);
    drop(owner);
    run.until_restarted(&pid, "waits=1");
    stop(&mut watch);
}

#[test]
fn two_listeners_start_one_daemon_between_them() {
    let run = Run::new();
    for session in ["login", "expiry"] {
        run.cli(&["start", "--session", session]);
    }
    let mut watches = ["login", "expiry"].map(|s| run.start(&["watch", "--session", s]));
    run.until("waits=2");
    let killed = run.kill_daemon();
    // A second daemon could not bind: its listener would end with the error.
    run.until_restarted(&killed, "waits=2");
    for watch in &mut watches {
        assert!(watch.try_wait().unwrap().is_none());
        stop(watch);
    }
}

#[test]
fn a_restart_keeps_listeners_and_a_stop_ends_them_saying_so() {
    let run = Run::new();
    let listeners = [("watch", "expiry"), ("watch --follow", "login")];
    for (_, session) in listeners {
        run.cli(&["start", "--session", session]);
    }
    let mut watches = listeners.map(|(command, session)| {
        let words: Vec<&str> = command.split(' ').chain(["--session", session]).collect();
        run.start(&words)
    });
    run.until("waits=2");
    run.cli(&["daemon", "restart"]);
    run.until("waits=2");
    for watch in &mut watches {
        assert!(watch.try_wait().unwrap().is_none());
    }
    run.cli(&["daemon", "stop"]);
    for (watch, (command, session)) in watches.into_iter().zip(listeners) {
        let ended = finish(watch);
        assert!(!ended.status.success());
        let said = String::from_utf8(ended.stderr).unwrap();
        let line = format!(
            "the daemon was stopped. Listen again with: substate {command} --session {session}"
        );
        assert!(said.contains(&line), "{said}");
    }
    assert_eq!(run.cli(&STATUS), "stopped\n");
    // The next daemon clears the stop: its listeners start it again.
    run.cli(&["start", "--session", "expiry"]);
    assert!(!run.home.join("stopped").exists());
}

#[test]
fn a_listener_starts_its_daemon_again_only_once() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let watch = run.start(&["watch", "--session", "expiry"]);
    run.until("waits=1");
    let killed = run.kill_daemon();
    run.until_restarted(&killed, "waits=1");
    run.kill_daemon();
    let ended = finish(watch);
    assert!(!ended.status.success());
    assert_eq!(run.cli(&STATUS), "stopped\n");
}

#[test]
fn a_listener_ends_with_the_error_when_its_daemon_will_not_start_again() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let watch = run.start(&["watch", "--session", "expiry"]);
    run.until("waits=1");
    // Hold the listener back while its daemon goes and the socket's path
    // becomes one no daemon can bind.
    let pid = run.daemon_pid();
    let startup = fs::File::open(run.home.join("startup.lock")).unwrap();
    startup.lock().unwrap();
    let socket = run.home.join("daemon.sock");
    kill(&pid);
    run.until_gone();
    fs::remove_file(&socket).unwrap();
    symlink(run.home.join("elsewhere"), &socket).unwrap();
    startup.unlock().unwrap();
    let ended = finish(watch);
    assert!(!ended.status.success());
    let said = String::from_utf8(ended.stderr).unwrap();
    assert!(said.contains("daemon failed to start"), "{said}");
    fs::remove_file(&socket).unwrap();
}

#[test]
fn wait_cancels_when_its_caller_exits() {
    let run = Run::new();
    let mut caller = Command::new("sh")
        .args([
            "-c",
            r#""$1" watch --session login & read -r line"#,
            "caller",
        ])
        .arg(cli_path())
        .env("SUBSTATE_FIXTURE", "login")
        .env("SUBSTATE_HOME", &run.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    run.until("waits=1");
    drop(caller.stdin.take());
    caller.wait().unwrap();
    run.until("active=1 waits=0");
}

fn turn_file(run: &Run) -> PathBuf {
    run.home
        .join("sessions/2026/12/18/rollout-example-test-thread.jsonl")
}

fn finish_turn(run: &Run) -> fs::File {
    fs::remove_file(run.home.join("busy")).unwrap();
    next_turn(run)
}

fn next_turn(run: &Run) -> fs::File {
    use std::io::Write;
    fs::write(run.home.join("next-turn"), "").unwrap();
    let mut writer = fs::OpenOptions::new()
        .append(true)
        .open(turn_file(run))
        .unwrap();
    writeln!(writer, "unread test content").unwrap();
    writer
}

fn codex(run: &Run) -> impl Fn(&str) -> Command + '_ {
    let file = turn_file(run);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    if !file.exists() {
        fs::write(&file, "").unwrap();
    }
    let stub = run.home.join("codex");
    fs::write(
        &stub,
        r#"#!/bin/sh
if test "$1" = app-server; then
    read -r init || exit 1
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
"#,
    )
    .unwrap();
    fs::set_permissions(stub, fs::Permissions::from_mode(0o700)).unwrap();
    // The agent's two commands inside Desktop: the background watch, and the
    // read it runs on a reminder.
    move |action| {
        let args: &[&str] = match action {
            "watch" => &["watch", "--session", "expiry"],
            "read" => &["watch", "--now", "--session", "expiry"],
            _ => unreachable!("expected watch or read"),
        };
        let mut cmd = run.command(args);
        cmd.env("CODEX_HOME", &run.home)
            .env("CODEX_THREAD_ID", "test-thread")
            .env("PATH", &run.home);
        cmd
    }
}

#[test]
fn idle_watch_allows_stale_reads_and_has_only_one_waiter() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let tool = codex(&run);
    let watch = tool("watch").spawn().unwrap();
    run.until("waits=1");
    for action in ["read", "watch", "read"] {
        assert_eq!(success(finish(tool(action).spawn().unwrap())), "");
    }
    // Saying what it is doing leaves the one listener running.
    let mut says = tool("watch");
    says.args(["--doing", "Wait for review"]);
    assert_eq!(success(finish(says.spawn().unwrap())), "");
    run.until("waits=1");
    run.collision();
    success(finish(watch));
    let first = tool("read").spawn().unwrap();
    let second = tool("read").spawn().unwrap();
    let output = success(finish(first)) + &success(finish(second));
    assert_eq!(output.matches("ahead of you in line").count(), 1);
    let messages = fs::read_to_string(run.home.join("queue")).unwrap();
    assert_eq!(messages.lines().count(), 1);
    run.until("waits=0");
}

#[test]
fn terminal_wait_and_codex_watch_share_a_collision_and_rearm() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let tool = codex(&run);
    let mut terminal = run.start(&["watch", "--session", "login"]);
    let watch = tool("watch").spawn().unwrap();
    run.until("active=2 waits=2");
    run.collision();
    success(finish(watch));
    // Going first doesn't wake the terminal's login session.
    run.until("waits=1");
    stop(&mut terminal);
    let read = || success(finish(tool("read").spawn().unwrap()));
    assert!(read().contains("ahead of you in line"));
    assert!(read().is_empty());

    let watch = tool("watch").spawn().unwrap();
    run.until("active=3 waits=1");
    run.cli(&ADVANCE);
    success(finish(watch));
    assert!(read().contains("resume"));
    assert!(read().is_empty());
    let reminders = fs::read_to_string(run.home.join("queue")).unwrap();
    assert_eq!(reminders.lines().count(), 2);
}

#[test]
fn terminal_and_codex_follow_restarts_without_duplicate_delivery() {
    let run = Run::new();
    for session in ["login", "expiry"] {
        run.cli(&["start", "--session", session]);
    }
    let tool = codex(&run);
    let mut terminal = run.start(&["watch", "--session", "login"]);
    let desktop = tool("watch").spawn().unwrap();
    run.until("active=2 waits=2");
    for _ in 0..2 {
        run.cli(&["daemon", "restart"]);
        run.until("active=2 waits=2");
    }
    run.collision();
    success(finish(desktop));
    // Going first doesn't wake the terminal's login session, restarts or not.
    run.until("waits=1");
    stop(&mut terminal);
    assert!(success(finish(tool("read").spawn().unwrap())).contains("ahead of you in line"));
    assert!(success(finish(tool("read").spawn().unwrap())).is_empty());
    assert_eq!(
        fs::read_to_string(run.home.join("queue"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn restart_rechecks_unread_advice_during_a_busy_turn() {
    let run = Run::new();
    let watch = busy_watch(&run);
    run.cli(&["daemon", "restart"]);
    run.until("waits=1");
    assert!(!run.home.join("queue").exists());
    let _writer = finish_turn(&run);
    success(finish(watch));
    let tool = codex(&run);
    assert!(success(finish(tool("read").spawn().unwrap())).contains("ahead of you in line"));
    assert!(success(finish(tool("read").spawn().unwrap())).is_empty());
}

#[test]
fn ending_an_idle_watch_exits_without_a_reminder() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let watch = codex(&run)("watch").spawn().unwrap();
    run.until("waits=1");
    run.cli(&["end", "--session", "expiry"]);
    assert_eq!(success(finish(watch)), "");
    assert!(!run.home.join("queue").exists());
    run.until("active=0 waits=0");
}

#[test]
fn ended_session_ignores_queued_reminders_and_rearming() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    success(finish(tool("watch").spawn().unwrap()));
    run.cli(&["end", "--session", "expiry"]);
    for action in ["read", "watch"] {
        assert_eq!(success(finish(tool(action).spawn().unwrap())), "");
        assert!(run.cli(&STATUS).contains("active=2 waits=0"));
    }
    assert_eq!(
        fs::read_to_string(run.home.join("queue"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

fn busy_watch(run: &Run) -> Child {
    run.collision();
    fs::write(run.home.join("busy"), "").unwrap();
    let mut watch = codex(run)("watch").spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !run.home.join("probes").exists() {
        assert!(watch.try_wait().unwrap().is_none() && Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!run.home.join("queue").exists());
    watch
}

#[test]
fn busy_watch_only_rechecks_on_thread_events_and_retires_without_one() {
    let run = Run::new();
    let watch = busy_watch(&run);
    run.until("waits=1");
    let file = turn_file(&run);
    fs::write(file.with_file_name("rollout-example-other.jsonl"), "other").unwrap();
    // A second advice batch and retirement both reach the daemon while the
    // thread stays busy. Neither should trigger another turn metadata request.
    run.cli(&ADVANCE);
    run.cli(&["end", "--session", "expiry"]);
    success(finish(watch));
    assert_eq!(
        fs::read_to_string(run.home.join("probes")).unwrap(),
        "busy\n"
    );
    assert!(!run.home.join("queue").exists());
}

#[test]
fn busy_turn_leaves_unread_advice_for_one_idle_reminder() {
    let run = Run::new();
    let watch = busy_watch(&run);
    run.cli(&ADVANCE);
    let _writer = finish_turn(&run);
    success(finish(watch));
    assert_eq!(
        fs::read_to_string(run.home.join("servers")).unwrap(),
        "init\n"
    );
    let tool = codex(&run);
    success(finish(tool("watch").spawn().unwrap()));
    assert_eq!(
        fs::read_to_string(run.home.join("queue"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(success(finish(tool("read").spawn().unwrap())).contains("resume"));
}

#[test]
fn rejected_queue_retries_on_a_new_completed_turn_and_delivers_once() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    let watch = unloaded_watch(&run, &tool);
    // With no reminder queued, the read prints the waiting advice.
    assert!(success(finish(tool("read").spawn().unwrap())).contains("ahead of you in line"));
    success(finish(tool("watch").spawn().unwrap()));
    run.cli(&ADVANCE);
    fs::remove_file(run.home.join("unloaded")).unwrap();
    let _writer = next_turn(&run);
    success(finish(watch));
    success(finish(tool("watch").spawn().unwrap()));
    assert_eq!(
        fs::read_to_string(run.home.join("queue"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let read = || success(finish(tool("read").spawn().unwrap()));
    assert!(read().contains("resume"));
    assert!(read().is_empty());
    let events = run.diagnostics();
    for event in [Event::QueueFailed, Event::Queued, Event::Consumed] {
        assert_eq!(events.iter().filter(|&&e| e == event).count(), 1);
    }
}

fn unloaded_watch(run: &Run, tool: &impl Fn(&str) -> Command) -> Child {
    fs::write(run.home.join("unloaded"), "").unwrap();
    let mut watch = tool("watch").spawn().unwrap();
    expect_rejection(run, &mut watch);
    watch
}

fn expect_rejection(run: &Run, watch: &mut Child) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::{BufRead, BufReader};
    let err = watch.stderr.as_mut().unwrap();
    let mut fds = [PollFd::new(err, PollFlags::IN)];
    let timeout = Timespec::try_from(Duration::from_secs(5)).unwrap();
    assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1);
    let mut message = String::new();
    BufReader::new(err).read_line(&mut message).unwrap();
    assert!(
        message.contains("substate watch --now --session expiry")
            && !message.contains("thread/queue")
    );
    assert!(!run.home.join("codex-test-thread").exists());
    assert!(!run.diagnostics().contains(&Event::Acknowledged));
    assert!(watch.try_wait().unwrap().is_none());
}

#[test]
fn repeated_queue_rejections_keep_one_watcher_until_retirement() {
    let run = Run::new();
    run.collision();
    let mut watch = unloaded_watch(&run, &codex(&run));
    let _writer = next_turn(&run);
    expect_rejection(&run, &mut watch);
    run.cli(&["end", "--session", "expiry"]);
    success(finish(watch));
    assert_eq!(
        fs::read_to_string(run.home.join("servers")).unwrap(),
        "init\n"
    );
    assert!(!run.home.join("queue").exists());
    let failures = run
        .diagnostics()
        .into_iter()
        .filter(|&e| e == Event::QueueFailed)
        .count();
    assert_eq!(failures, 2);
}

#[test]
fn uncertain_queue_failure_leaves_advice_for_an_explicit_read() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    fs::write(run.home.join("unknown"), "").unwrap();
    let result = finish(tool("watch").spawn().unwrap());
    assert!(!result.status.success());
    let error = String::from_utf8(result.stderr).unwrap();
    assert!(error.contains("substate watch --now --session expiry") && !error.contains("private"));
    assert!(run.diagnostics().contains(&Event::QueueFailed));
    assert!(!run.home.join("codex-test-thread").exists());
    assert!(
        run.cli(&["watch", "--session", "expiry"])
            .contains("ahead of you in line")
    );
}

#[test]
fn failed_codex_read_keeps_the_reminder_and_counts_only_the_retry() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    success(finish(tool("watch").spawn().unwrap()));
    let failed = tool("read")
        .env("SUBSTATE_FIXTURE", "invalid")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(!run.diagnostics().contains(&Event::Consumed));
    let text = success(finish(tool("read").spawn().unwrap()));
    assert!(text.contains("ahead of you in line"));
    assert_eq!(
        run.diagnostics()
            .iter()
            .filter(|&&e| e == Event::Consumed)
            .count(),
        1
    );
}

#[test]
fn codex_reminders_survive_direct_reads_until_read_in_the_thread() {
    let run = Run::new();
    run.collision();
    let queue = run.home.join("queue");
    let tool = codex(&run);
    let invoke = |action| success(finish(tool(action).spawn().unwrap()));
    for _ in 0..7 {
        invoke("watch");
    }
    assert_eq!(fs::read_to_string(&queue).unwrap().lines().count(), 1);
    // A read outside the thread prints the advice and keeps the reminder.
    assert!(
        run.cli(&["watch", "--now", "--session", "expiry"])
            .contains("ahead of you in line")
    );
    invoke("watch");
    assert_eq!(fs::read_to_string(&queue).unwrap().lines().count(), 1);
    // Reading in the thread clears it, also when the reminder was deleted.
    assert_eq!(invoke("read"), "");
    run.cli(&ADVANCE);
    run.cli(&["daemon", "restart"]);
    invoke("watch");
    assert!(invoke("read").contains("resume"));
    assert_eq!(invoke("read"), "");
    let messages = fs::read_to_string(queue).unwrap();
    assert_eq!(messages.lines().count(), 2);
    assert!(messages.contains("substate watch --now --session expiry"));
    assert!(!messages.contains("session.ts"));
}

#[test]
fn watch_without_a_codex_cli_falls_back_to_exiting_on_advice() {
    let run = Run::new();
    run.collision();
    let result = codex(&run)("watch").env("PATH", "").output().unwrap();
    assert!(String::from_utf8_lossy(&result.stderr).contains("Codex reminders are unavailable"));
    assert!(success(result).contains("ahead of you in line"));
    assert!(!run.home.join("queue").exists());
}

#[test]
fn a_queue_is_one_run_command_and_never_falls_back_to_local_execution() {
    let run = Run::new();
    let help = run.cli(&["help", "run"]);
    assert!(help.contains("--queue <NAME>") && help.contains("[CMD]..."));
    assert!(help.contains("--clear <JOB>"));
    assert!(help.contains("substate/queues/NAME"));
    for gone in [
        "run --local",
        "create-queue",
        "resolve-queue",
        "substate queues",
        "--personal",
    ] {
        assert!(!help.contains(gone), "{gone}");
    }
    for args in [
        &["run", "build", "--", "/bin/true"][..],
        &["run", "--local", "build", "--limit", "2", "--", "/bin/true"],
        &["run", "--queue", "build", "--"],
        &["run", "--queue", "build", "--", "/bin/true"],
        &["run", "--queue", "build", "--limit", "0", "--", "/bin/true"],
        &["run", "--queue", "build", "--limit", "2"],
        &["run", "--queue", "build", "--clear", "bad"],
        &["queues"],
        &["create-queue", "build", "--limit", "2"],
        &[
            "resolve-queue",
            "build",
            &"ab".repeat(16),
            "--confirm-stopped",
        ],
    ] {
        assert!(!finish(run.start(args)).status.success(), "{args:?}");
    }
    assert!(!run.home.exists());
    let marker = run.parent.path().join("started");
    let failed = run
        .command(&[
            "run",
            "--queue",
            "deploy",
            "--limit",
            "1",
            "--",
            "/usr/bin/touch",
        ])
        .arg(&marker)
        .env_remove("SUBSTATE_FIXTURE")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("substate login"));
    assert!(!marker.exists() && !run.home.join("daemon.sock").exists());
}

#[test]
fn watch_takes_keys_and_prefixes_and_wait_is_no_longer_a_command() {
    let run = Run::new();
    assert!(
        run.cli(&["help", "watch"])
            .contains("Usage: substate watch [OPTIONS] [KEY]...")
    );
    for args in [
        &["wait", "--session", "login"][..],
        &["wait", "test/login", "--session", "login", "--json"],
        // Patterns take * and **; a trailing slash and ** mid-way do not.
        &["watch", "test/", "--session", "login", "--json"],
        &["watch", "test/**/x", "--session", "login", "--json"],
        &["watch", "test//", "--session", "login"],
    ] {
        let output = finish(run.start(args));
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn set_commit_rejects_bad_ids_and_duplicates_before_daemon_start() {
    let run = Run::new();
    let help = run.cli(&["help", "set"]);
    assert!(help.contains("Usage: substate set [OPTIONS] <KEY> <VALUE>"));
    let id = "a".repeat(40);
    for flags in [
        &["--commit"][..],
        &["--commit", ""],
        &["--commit", "main"],
        &["--commit", &"f".repeat(65)],
        &["--commit", &id, "--commit", &id],
        &["--commit", "deadbeef\n"],
    ] {
        let output = run
            .command(&["set", "build/linux", "staged"])
            .args(flags)
            .args(["--session", "login"])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{flags:?}");
    }
    assert!(!run.home.exists());
}

#[test]
fn reservation_commands_are_gone() {
    let run = Run::new();
    let help = run.cli(&["--help"]);
    for verb in ["create-resource", "take", "release"] {
        assert!(!help.contains(&format!("substate {verb} ")));
        let output = finish(run.start(&[verb, "sim", "--session", "login"]));
        assert!(!output.status.success());
    }
    assert!(!run.home.exists());
}

#[test]
fn read_requires_a_session_and_one_key() {
    let run = Run::new();
    for args in [
        &["read"][..],
        &["read", "--session", "login"],
        &["read", "bad\nkey", "--session", "login"],
        &["read", "a", "b", "--session", "login"],
        &["keys", "a", "b", "--session", "login"],
    ] {
        assert!(!finish(run.start(args)).status.success());
    }
    assert!(!run.home.exists());
}

#[test]
fn login_validates_the_worktree_and_fresh_home_before_contacting_a_service() {
    let run = Run::new();
    let dir = run.home.with_file_name("repo");
    fs::create_dir(&dir).unwrap();
    let login = |words: &[&str]| {
        let result = run
            .command(&["login"])
            .env_remove("SUBSTATE_FIXTURE")
            .args(words)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(!result.status.success() && result.stdout.is_empty());
        String::from_utf8(result.stderr).unwrap()
    };
    let local = ["--local", "8443", "--cert", "missing.pem"];
    assert!(run.cli(&["--help"]).contains("substate login"));
    assert!(login(&["--local", "8443"]).contains("--cert <FILE>"));
    let error = login(&local);
    assert!(error.contains("Git worktree") && error.contains("git status"));
    assert!(!error.contains(dir.to_str().unwrap()));
    init_repo(&dir);
    assert!(login(&local).contains("certificate"));
    let token = run.home.join("token");
    fs::write(&token, "operator-grant").unwrap();
    let error = login(&local);
    assert!(error.contains("fresh private") && !error.contains("operator-grant"));
    assert!(fs::read_to_string(token).unwrap() == "operator-grant");
    assert!(!run.home.join("paired.json").exists());
    assert!(!run.home.join("daemon.sock").exists());
}

#[test]
fn first_start_without_credentials_points_to_login_and_leaves_no_daemon() {
    let run = Run::new();
    let output = run
        .command(&["start", "--session", "first"])
        .env_remove("SUBSTATE_FIXTURE")
        .env_remove("SUBSTATE_HOME")
        .current_dir(run.parent.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("substate login"));
    let home = run.parent.path().join(".substate");
    for name in ["daemon.sock", "live.json", "paired.json"] {
        assert!(!home.join(name).exists());
    }
}

#[test]
fn explicit_home_overrides_the_default_without_touching_a_neighbour() {
    let run = Run::new();
    let default = run.parent.path().join(".substate");
    fs::create_dir(&default).unwrap();
    fs::write(default.join("keep"), "unchanged").unwrap();
    run.cli(&["start", "--session", "login"]);
    assert_eq!(fs::read_dir(&default).unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(default.join("keep")).unwrap(),
        "unchanged"
    );
    assert!(run.home.join("daemon.sock").exists());
    run.cli(&["end", "--session", "login"]);
    run.cli(&["daemon", "stop"]);
}

#[test]
fn login_creates_a_private_default_home_without_configuring_tools_or_starting_work() {
    let run = Run::new();
    let user = run.parent.path();
    let repo = user.join("repo");
    fs::create_dir(&repo).unwrap();
    init_repo(&repo);
    let output = run
        .command(&["login", "--local", "8443", "--cert", "missing.pem"])
        .env_remove("SUBSTATE_FIXTURE")
        .env_remove("SUBSTATE_HOME")
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("certificate"));
    let home = user.join(".substate");
    assert_eq!(home.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    for name in ["daemon.sock", "paired.json", "live.json"] {
        assert!(!home.join(name).exists());
    }
    for name in [".agents", ".codex", ".claude"] {
        assert!(!user.join(name).exists());
    }
}

const INSTALL: [&str; 2] = ["skills", "install"];
const UNINSTALL: [&str; 2] = ["skills", "uninstall"];

#[test]
fn skills_are_opt_in_and_skip_unconfigured_tools() {
    let run = Run::new();
    let user = run.parent.path();
    assert!(run.cli(&["help", "skills"]).contains("install"));
    assert!(
        !finish(run.start(&["skills", "install", "extra"]))
            .status
            .success()
    );
    assert!(run.cli(&INSTALL).contains("not detected"));
    run.cli(&UNINSTALL);
    assert_eq!(fs::read_dir(user).unwrap().count(), 0);

    fs::create_dir(user.join(".claude")).unwrap();
    run.cli(&INSTALL);
    assert!(
        user.join(".claude/skills/substate-before-coding/SKILL.md")
            .is_file()
    );
    assert!(!user.join(".agents").exists());
    assert!(!run.home.exists());
}

#[test]
fn skills_share_the_embedded_guide_and_leave_neighbouring_files_alone() {
    let run = Run::new();
    let user = run.parent.path();
    for tool in [".codex", ".claude"] {
        fs::create_dir(user.join(tool)).unwrap();
    }
    let codex = user.join(".agents/skills/substate-before-coding");
    let claude = user.join(".claude/skills/substate-before-coding");
    run.cli(&INSTALL);
    assert!(run.cli(&INSTALL).contains("already installed"));
    for dir in [&codex, &claude] {
        let path = dir.join("SKILL.md");
        assert_eq!(fs::read(&path).unwrap(), include_bytes!("../SKILL.md"));
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    fs::write(claude.join("keep"), "mine").unwrap();
    fs::remove_dir(user.join(".codex")).unwrap();
    run.cli(&UNINSTALL);
    run.cli(&UNINSTALL);
    assert!(!codex.exists());
    assert!(!claude.join("SKILL.md").exists());
    assert_eq!(fs::read_to_string(claude.join("keep")).unwrap(), "mine");
    assert!(!run.home.exists());
}

#[test]
fn skills_replace_the_former_name_but_never_an_edited_guide() {
    let run = Run::new();
    let user = run.parent.path();
    fs::create_dir(user.join(".claude")).unwrap();
    let former = user.join(".claude/skills/substate");
    let named = user.join(".claude/skills/substate-before-coding");
    let guide = include_bytes!("../SKILL.md");
    let put = |text: &[u8]| {
        fs::create_dir_all(&former).unwrap();
        fs::write(former.join("SKILL.md"), text).unwrap();
    };

    put(guide);
    assert!(
        run.cli(&INSTALL)
            .contains("now named substate-before-coding")
    );
    assert!(!former.exists());
    assert_eq!(fs::read(named.join("SKILL.md")).unwrap(), guide);

    // A release's own guide goes from both names.
    put(guide);
    run.cli(&UNINSTALL);
    assert!(!former.exists() && !named.exists());

    put(b"mine");
    for action in [&INSTALL, &UNINSTALL] {
        let result = finish(run.start(action));
        assert!(!result.status.success());
        let said = String::from_utf8_lossy(&result.stderr).into_owned();
        assert!(said.contains("skills/substate: ") && said.contains("unchanged"));
        assert_eq!(fs::read(former.join("SKILL.md")).unwrap(), b"mine");
        assert!(!named.exists());
    }
}

#[test]
fn skills_respect_config_overrides_and_never_replace_user_edits() {
    let run = Run::new();
    let user = run.parent.path();
    let custom = user.join("custom");
    fs::create_dir(&custom).unwrap();
    let invoke = |args: &[&str]| {
        run.command(args)
            .env("CLAUDE_CONFIG_DIR", &custom)
            .env("CODEX_HOME", user.join("agent"))
            .output()
            .unwrap()
    };
    fs::create_dir(user.join("agent")).unwrap();
    success(invoke(&INSTALL));
    assert!(
        user.join(".agents/skills/substate-before-coding/SKILL.md")
            .is_file()
    );
    assert!(!user.join(".claude").exists());
    assert!(!user.join(".codex").exists());
    let file = custom.join("skills/substate-before-coding/SKILL.md");
    let mut edited = fs::read(&file).unwrap();
    edited[0] = b'!';
    fs::write(&file, &edited).unwrap();
    for action in [&INSTALL, &UNINSTALL] {
        let result = invoke(action);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("unchanged"));
        assert_eq!(fs::read(&file).unwrap(), edited);
    }
}

#[test]
fn skills_reject_redirected_tool_roots_even_with_a_trailing_slash() {
    for root in [".agents", "claude-override"] {
        let run = Run::new();
        let user = run.parent.path();
        let other = user.join("other");
        fs::create_dir(&other).unwrap();
        if root == ".agents" {
            fs::create_dir(user.join(".codex")).unwrap();
        }
        symlink(&other, user.join(root)).unwrap();
        let rejected = |args: &[&str]| {
            let result = run
                .command(args)
                .env("CLAUDE_CONFIG_DIR", user.join("claude-override/"))
                .output()
                .unwrap();
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("non-symlink"));
        };
        rejected(&INSTALL);
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
        let folder = other.join("skills/substate-before-coding");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("SKILL.md");
        let text = include_bytes!("../SKILL.md");
        fs::write(&path, text).unwrap();
        rejected(&UNINSTALL);
        assert_eq!(fs::read(path).unwrap(), text);
    }
}

#[test]
fn skills_reject_ambiguous_destinations_before_writing_either_guide() {
    let run = Run::new();
    let user = run.parent.path();
    fs::create_dir(user.join(".codex")).unwrap();
    for var in ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
        let result = run
            .command(&INSTALL)
            .current_dir(user)
            .env(var, ".")
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("absolute"));
    }
    assert_eq!(fs::read_dir(user).unwrap().count(), 1);
}

#[test]
fn start_accepts_optional_personal_labels_in_any_order_and_rejects_bad_values() {
    let run = Run::new();
    let help = run.cli(&["help", "start"]);
    assert!(help.contains("--title <TEXT>") && help.contains("--repository-name <LABEL>"));
    for flags in [
        &["--title"][..],
        &["--title", "first", "--title", "second"],
        &["--session", "billing"],
        &["--title", "x\ny"],
        &["--title", "  "],
        &["--repository-name", "https://example.test/x/y"],
        &["--repository-name", "../other"],
        &["--repository-name", "first", "--repository-name", "second"],
        &["--unknown", "value"],
    ] {
        let output = run
            .command(&["start", "--session", "login"])
            .args(flags)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
    assert!(!run.home.exists());
    run.cli(&[
        "start",
        "--title",
        "Fix login 🔑",
        "--session",
        "login",
        "--repository-name",
        "owner/project",
    ]);
    run.cli(&[
        "start",
        "--repository-name",
        "",
        "--title",
        "",
        "--session",
        "login",
    ]);
    assert!(run.cli(&STATUS).contains("active=1"));
    assert!(!run.cli(&["daemon", "diagnostics"]).contains("Fix login"));
}

fn reply_to_start(socket: &UnixListener, success: bool) -> serde_json::Value {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        if let Ok((stream, _)) = socket.accept() {
            break stream;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    };
    stream.set_nonblocking(false).unwrap();
    let mut frame = String::new();
    BufReader::new(&mut stream).read_line(&mut frame).unwrap();
    let request: Value = serde_json::from_str(&frame).unwrap();
    assert!(request.get("Session").is_some());
    let reply = if success {
        json!("Done")
    } else {
        json!({"Error":"private message"})
    };
    writeln!(stream, "{reply}").unwrap();
    request["Session"].clone()
}

#[test]
fn a_session_takes_its_title_from_claude_code_until_titles_are_off() {
    use serde_json::{Value, json};

    let (home, socket, _usage) = counting_daemon();
    let config = tempfile::tempdir().unwrap();
    let project = config.path().join("projects").join("elsewhere");
    fs::create_dir_all(&project).unwrap();
    let record = json!({"type":"custom-title","customTitle":"Fix sign-in","sessionId":"s-1"});
    let file = format!("{}\n{record}\n", json!({"type":"user","message":"private"}));
    fs::write(project.join("s-1.jsonl"), file).unwrap();
    let start = |id: &str| {
        let mut cmd = session_command(home.path(), "start");
        cmd.args(["--doing", " Fix  the\ntest "]);
        cmd.env("CLAUDE_CONFIG_DIR", config.path())
            .env("CLAUDE_CODE_SESSION_ID", id)
            .env("CLAUDE_CODE_ENTRYPOINT", "claude-desktop")
            .env_remove("CODEX_THREAD_ID");
        let child = cmd.spawn().unwrap();
        let request = reply_to_start(&socket, true);
        assert!(finish(child).status.success());
        assert!(!request.to_string().contains("private message"));
        assert_eq!(request["surface"], "app");
        [&request["title"], &request["doing"]].map(Value::clone)
    };
    let doing = Value::from("Fix the test");
    assert_eq!(start("s-1"), ["Fix sign-in".into(), doing.clone()]);
    assert_eq!(start("s-2"), [Value::Null, doing.clone()]);
    assert_eq!(start("../elsewhere/s-1"), [Value::Null, doing]);
    fs::write(home.path().join("titles"), "off\n").unwrap();
    assert_eq!(start("s-1"), ["", ""]);
}

/// A fake daemon with no pairing or network, and the socket its counts
/// arrive on: the separate completion frame can be inspected even when
/// the real command contains private labels.
fn counting_daemon() -> (
    tempfile::TempDir,
    UnixListener,
    std::os::unix::net::UnixDatagram,
) {
    let home = tempfile::tempdir().unwrap();
    fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = UnixListener::bind(home.path().join("daemon.sock")).unwrap();
    socket.set_nonblocking(true).unwrap();
    let usage = std::os::unix::net::UnixDatagram::bind(home.path().join("usage.sock")).unwrap();
    usage.set_nonblocking(true).unwrap();
    (home, socket, usage)
}

fn session_command(home: &std::path::Path, verb: &str) -> Command {
    let mut cmd = Command::new(cli_path());
    // Cargo runs tests in a Git checkout, where start asks before it connects.
    cmd.current_dir(home)
        .env_clear()
        .env("SUBSTATE_HOME", home)
        .args([verb, "--session", "private"])
        .stderr(Stdio::piped());
    cmd
}

#[test]
fn command_counts_carry_one_install_value_and_the_invoking_shell_can_disable_them() {
    use serde_json::{Value, json};

    let (home, socket, usage) = counting_daemon();
    let mut installs = Vec::new();
    for (enabled, success) in [(true, true), (true, false), (false, true)] {
        let mut cmd = session_command(home.path(), "start");
        // With a line of its own, start asks for no old one after.
        cmd.args(["--title", "secret", "--doing", "secret"]);
        if !enabled {
            cmd.env("SUBSTATE_ANALYTICS", "0");
        }
        let child = cmd.spawn().unwrap();
        reply_to_start(&socket, success);
        assert_eq!(finish(child).status.success(), success);
        let mut buf = [0; 256];
        if enabled {
            let n = usage.recv(&mut buf).unwrap();
            let mut sent = serde_json::from_slice::<Value>(&buf[..n]).unwrap();
            installs.push(sent.as_object_mut().unwrap().remove("install").unwrap());
            assert_eq!(sent, json!({"command":"start","success":success}));
        }
        assert_eq!(
            usage.recv(&mut buf).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            socket.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    // The same home sends the same value each time, kept for its owner alone.
    assert_eq!(installs[0].as_array().unwrap().len(), 16);
    assert_eq!(installs[0], installs[1]);
    let kept = fs::metadata(home.path().join("analytics-id")).unwrap();
    assert_eq!((kept.len(), kept.permissions().mode() & 0o777), (16, 0o600));
}

#[test]
fn a_read_is_not_counted() {
    let (home, socket, usage) = counting_daemon();
    let child = session_command(home.path(), "keys").spawn().unwrap();
    reply_to_start(&socket, true);
    finish(child);
    assert_eq!(
        usage.recv(&mut [0; 256]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!home.path().join("analytics-id").exists());
}

#[path = "../../../tests/fixtures/worktrees.rs"]
mod worktrees;
fn grant(base: &std::path::Path, repo: &worktrees::Repo) {
    let path = base.join("paired.json");
    let (_, repository) = substate_observation::discover(&repo.main).unwrap();
    let data = serde_json::json!({"repository":repository,"token":"fake","endpoint":"Hosted"});
    fs::write(&path, data.to_string()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_command_says_that_what_the_session_is_doing_is_old() {
    let run = Run::new();
    let repo = worktrees::Repo::new();
    let run_in_repo = |args: &[&str]| {
        let mut cmd = run.command(args);
        cmd.env_remove("SUBSTATE_FIXTURE").current_dir(&repo.main);
        let output = finish(cmd.spawn().unwrap());
        let said = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {said}");
        said
    };
    let says = |line: &str| run_in_repo(&["start", "--session", "fix", "--doing", line]);
    let old = "You said \"Fix the test\" before your last wake or branch.";
    run_in_repo(&["track"]);
    run_in_repo(&["start"]);
    says("Fix the test");
    assert!(!run_in_repo(&["keys", "--session", "fix"]).contains(old));
    worktrees::git(&repo.main, &["switch", "-qc", "next"]);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !run_in_repo(&["keys", "--session", "fix"]).contains(old) {
        assert!(Instant::now() < deadline, "never said to be old");
    }
    says("Land it");
    assert!(!run_in_repo(&["keys", "--session", "fix"]).contains("You said"));
    run_in_repo(&["daemon", "stop"]);
}

#[test]
fn login_routes_linked_worktrees_without_replacing_the_first_pairing() {
    let run = Run::new();
    let first = worktrees::Repo::new();
    let second = worktrees::Repo::new();
    worktrees::git(
        &second.linked,
        &["checkout", "-q", "--detach", &second.base],
    );
    let home = run.parent.path().join(".substate");
    let login = |dir: &std::path::Path| {
        let result = run
            .command(&["login", "--local", "8443", "--cert", "missing.pem"])
            .env_remove("SUBSTATE_FIXTURE")
            .env_remove("SUBSTATE_HOME")
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(!result.status.success());
        String::from_utf8(result.stderr).unwrap()
    };
    assert!(login(&first.main).contains("certificate"));
    grant(&home, &first);
    let primary = fs::read(home.join("paired.json")).unwrap();
    assert!(login(&first.linked).contains("fresh private"));
    let unpaired = run
        .command(&["report"])
        .env_remove("SUBSTATE_FIXTURE")
        .env_remove("SUBSTATE_HOME")
        .current_dir(&second.main)
        .output()
        .unwrap();
    assert!(!unpaired.status.success());
    assert!(String::from_utf8_lossy(&unpaired.stderr).contains("substate login"));

    assert!(login(&second.main).contains("certificate"));
    let other = fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    assert_eq!(
        other.metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    // A misplaced credential must never select the wrong workspace.
    grant(&other, &first);
    assert!(login(&second.linked).contains("another repository"));
    grant(&other, &second);
    assert!(login(&second.linked).contains("fresh private"));
    assert_eq!(fs::read(home.join("paired.json")).unwrap(), primary);
}

#[test]
fn discovery_leaves_standard_input_to_the_plan_it_reviews() {
    let repo = worktrees::Repo::new();
    fs::create_dir(repo.main.join("ci")).unwrap();
    // A value of `-` comes from the script's standard input, never discovery's.
    fs::write(
        repo.main.join("ci/report.sh"),
        "substate set deploy/web ready\nsubstate set checks/api -\n",
    )
    .unwrap();
    worktrees::git(&repo.main, &["add", "ci"]);
    worktrees::git(&repo.main, &["commit", "-m", "publishers"]);
    let run = Run::new();
    let discover = |mode: &str, input: &[u8]| -> serde_json::Value {
        use std::io::Write;
        let mut child = run
            .command(&["discover", mode, "--json"])
            .current_dir(&repo.main)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        // A mode that reads nothing may exit before this is written.
        let _ = child.stdin.take().unwrap().write_all(input);
        serde_json::from_str(&success(finish(child))).unwrap()
    };
    let proposed = discover("--propose", br#"{"from":"stdin"}"#);
    let plan = &proposed["plan"];
    assert_eq!(plan["reports"].as_array().unwrap().len(), 1, "{plan}");
    assert_eq!(plan["reports"][0]["key"], "deploy/web");
    let reviewed = discover("--review", &serde_json::to_vec(plan).unwrap());
    assert_eq!(&reviewed["plan"], plan);
}

fn init_repo(dir: &std::path::Path) {
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn help_lists_the_core_commands_and_all_lists_the_rest() {
    let run = Run::new();
    let help = run.cli(&["--help"]);
    assert_eq!(help, run.cli(&[]), "bare substate prints help");
    for core in ["  watch ", "  set ", "  run ", "substate login"] {
        assert!(help.contains(core), "{core}");
    }
    let all = run.cli(&["help", "--all"]);
    for more in ["  discover ", "  watch-file ", "  fixture "] {
        assert!(!help.contains(more) && all.contains(more), "{more}");
    }
    let typo = finish(run.start(&["wtach"]));
    assert!(String::from_utf8_lossy(&typo.stderr).contains("'watch'"));
}

#[test]
fn help_in_colour_keeps_clap_styles_and_paints_the_command_lists() {
    let run = Run::new();
    let help = run.cli(&["--color", "always", "--help"]);
    assert_eq!(
        help,
        run.cli(&["--color", "always"]),
        "bare substate paints alike"
    );
    assert!(help.contains("\x1b[1mUsage:\x1b[0m"), "{help:?}");
    assert!(help.contains("\x1b[1mSet up:\x1b[0m\n  \x1b[36mtrack\x1b[0m  "));
    let all = run.cli(&["--color", "always", "help", "--all"]);
    assert!(all.contains("\x1b[1mMore:\x1b[0m\n  \x1b[36m"), "{all:?}");
    // A command's own help keeps clap's styles alone.
    let set = run.cli(&["--color", "always", "help", "set"]);
    assert!(set.contains("\x1b[1mUsage:\x1b[0m"), "{set:?}");
    assert!(!run.cli(&["help", "set"]).contains('\x1b'));
}
