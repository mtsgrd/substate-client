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
    let login = run.start(&["watch", "--session", "login"]);
    run.until("active=1 waits=1");
    run.cli(&ADVANCE);
    for id in ["billing", "expiry"] {
        run.cli(&["start", "--session", id]);
        run.cli(&ADVANCE);
    }
    assert!(success(finish(login)).contains("Continue"));
    assert!(
        run.cli(&["watch", "--session", "expiry"])
            .contains("precedence")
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
fn cancelled_wait_keeps_observation_until_explicit_end() {
    let run = Run::new();
    let mut child = run.start(&["watch", "--session", "login"]);
    run.until("waits=1");
    assert!(
        !finish(run.start(&["watch", "--session", "login"]))
            .status
            .success()
    );
    child.kill().unwrap();
    child.wait().unwrap();
    run.until("active=1 waits=0");
    run.cli(&ADVANCE);
    let wait = run.start(&["watch", "--session", "login"]);
    run.until("waits=1");
    run.cli(&["end", "--session", "login"]);
    assert!(!finish(wait).status.success());
    run.until("active=0 waits=0");
}

#[test]
fn crash_recovers_stale_socket_and_only_unconfirmed_output() {
    let run = Run::new();
    // Own the process we crash. All other tests let the CLI start it.
    let mut daemon = run.start(&["--serve"]);
    run.until("running");
    run.collision();
    assert!(
        run.cli(&["watch", "--session", "login"])
            .contains("Continue")
    );
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader); // guarantee a broken pipe before the CLI can print
    let pending = run
        .command(&["read", "--session", "expiry"])
        .stdout(std::os::fd::OwnedFd::from(writer))
        .spawn()
        .unwrap();
    assert!(!finish(pending).status.success());
    run.until("waits=0");
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    assert!(run.home.join("daemon.sock").exists());

    let replay = run.cli(&["watch", "--session", "expiry"]);
    assert!(replay.contains("Replaying") && replay.contains("precedence"));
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

#[test]
fn peek_only_notifies_and_read_drains_once_without_blocking() {
    let run = Run::new();
    let peek = run.start(&["peek", "--session", "expiry"]);
    run.until("waits=1");
    assert_eq!(run.cli(&["read", "--session", "expiry"]), "");
    run.until("waits=1");
    run.collision();
    assert_eq!(success(finish(peek)), "3\n");
    assert_eq!(run.cli(&["peek", "--session", "expiry"]), "3\n");
    assert!(!run.diagnostics().contains(&Event::Acknowledged));
    assert_eq!(
        run.diagnostics()
            .iter()
            .filter(|&&e| e == Event::Expected)
            .count(),
        1
    );
    let output = run.cli(&["read", "--session", "expiry"]);
    assert!(output.contains("precedence"));
    assert_eq!(output.lines().count(), 1);
    assert_eq!(run.cli(&["read", "--session", "expiry"]), "");
    run.cli(&["daemon", "restart"]);
    assert_eq!(run.cli(&["read", "--session", "expiry"]), "");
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
    move |action| {
        let mut cmd = run.command(&["codex", action, "--session", "expiry"]);
        cmd.env("CODEX_HOME", &run.home)
            .env("CODEX_THREAD_ID", "test-thread")
            .env("PATH", &run.home);
        cmd
    }
}

#[test]
fn idle_watch_allows_stale_receives_and_has_only_one_waiter() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let tool = codex(&run);
    let watch = tool("watch").spawn().unwrap();
    run.until("waits=1");
    for action in ["receive", "dismiss", "watch", "receive"] {
        assert_eq!(success(finish(tool(action).spawn().unwrap())), "");
    }
    run.until("waits=1");
    run.collision();
    success(finish(watch));
    let first = tool("receive").spawn().unwrap();
    let second = tool("receive").spawn().unwrap();
    let output = success(finish(first)) + &success(finish(second));
    assert_eq!(output.matches("precedence").count(), 1);
    let messages = fs::read_to_string(run.home.join("queue")).unwrap();
    assert_eq!(messages.lines().count(), 1);
    run.until("waits=0");
}

#[test]
fn terminal_wait_and_codex_watch_share_a_collision_and_rearm() {
    let run = Run::new();
    run.cli(&["start", "--session", "expiry"]);
    let tool = codex(&run);
    let terminal = run.start(&["watch", "--session", "login"]);
    let watch = tool("watch").spawn().unwrap();
    run.until("active=2 waits=2");
    run.collision();
    assert!(success(finish(terminal)).contains("Continue"));
    success(finish(watch));
    let receive = || success(finish(tool("receive").spawn().unwrap()));
    assert!(receive().contains("precedence"));
    assert!(receive().is_empty());

    let watch = tool("watch").spawn().unwrap();
    run.until("active=3 waits=1");
    run.cli(&ADVANCE);
    success(finish(watch));
    assert!(receive().contains("resume"));
    assert!(receive().is_empty());
    let reminders = fs::read_to_string(run.home.join("queue")).unwrap();
    assert_eq!(reminders.lines().count(), 2);
    for name in ["login", "billing"] {
        assert!(run.cli(&["read", "--session", name]).is_empty());
    }
}

#[test]
fn terminal_and_codex_follow_restarts_without_duplicate_delivery() {
    let run = Run::new();
    for session in ["login", "expiry"] {
        run.cli(&["start", "--session", session]);
    }
    let tool = codex(&run);
    let terminal = run.start(&["wait", "--session", "login"]);
    let desktop = tool("watch").spawn().unwrap();
    run.until("active=2 waits=2");
    for _ in 0..2 {
        run.cli(&["daemon", "restart"]);
        run.until("active=2 waits=2");
    }
    run.collision();
    assert_eq!(success(finish(terminal)).matches("Continue").count(), 1);
    success(finish(desktop));
    assert!(success(finish(tool("receive").spawn().unwrap())).contains("precedence"));
    assert!(run.cli(&["read", "--session", "login"]).is_empty());
    assert!(success(finish(tool("receive").spawn().unwrap())).is_empty());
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
    assert!(success(finish(tool("receive").spawn().unwrap())).contains("precedence"));
    assert!(success(finish(tool("receive").spawn().unwrap())).is_empty());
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
    for action in ["receive", "watch"] {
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
    assert!(success(finish(tool("receive").spawn().unwrap())).contains("resume"));
}

#[test]
fn busy_turn_that_catches_up_stays_armed_for_new_advice() {
    let run = Run::new();
    let watch = busy_watch(&run);
    assert!(
        run.cli(&["read", "--session", "expiry"])
            .contains("precedence")
    );
    let _writer = finish_turn(&run);
    run.until("waits=1");
    assert!(!run.home.join("queue").exists());
    run.cli(&ADVANCE);
    success(finish(watch));
    assert!(success(finish(codex(&run)("receive").spawn().unwrap())).contains("resume"));
}

#[test]
fn rejected_queue_retries_on_a_new_completed_turn_and_delivers_once() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    let watch = unloaded_watch(&run, &tool);
    assert!(success(finish(tool("receive").spawn().unwrap())).is_empty());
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
    let receive = || success(finish(tool("receive").spawn().unwrap()));
    assert!(receive().contains("resume"));
    assert!(receive().is_empty());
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
        message.contains("substate read --session expiry") && !message.contains("thread/queue")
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
fn direct_read_after_queue_rejection_cancels_the_retry() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    let watch = unloaded_watch(&run, &tool);
    assert!(
        run.cli(&["read", "--session", "expiry"])
            .contains("precedence")
    );
    fs::remove_file(run.home.join("unloaded")).unwrap();
    let _writer = next_turn(&run);
    run.cli(&["end", "--session", "expiry"]);
    success(finish(watch));
    assert!(!run.home.join("queue").exists());
    assert!(!run.diagnostics().contains(&Event::Queued));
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
    assert!(error.contains("substate read --session expiry") && !error.contains("private"));
    assert!(run.diagnostics().contains(&Event::QueueFailed));
    assert!(!run.home.join("codex-test-thread").exists());
    assert!(
        run.cli(&["read", "--session", "expiry"])
            .contains("precedence")
    );
}

#[test]
fn failed_codex_read_keeps_the_reminder_and_counts_only_the_retry() {
    let run = Run::new();
    run.collision();
    let tool = codex(&run);
    success(finish(tool("watch").spawn().unwrap()));
    let failed = tool("receive")
        .env("SUBSTATE_FIXTURE", "invalid")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(!run.diagnostics().contains(&Event::Consumed));
    let text = success(finish(tool("receive").spawn().unwrap()));
    assert!(text.contains("precedence"));
    assert_eq!(
        run.diagnostics()
            .iter()
            .filter(|&&e| e == Event::Consumed)
            .count(),
        1
    );
}

#[test]
fn codex_reminders_survive_direct_reads_and_manual_dismissal() {
    let run = Run::new();
    run.collision();
    let queue = run.home.join("queue");
    let tool = codex(&run);
    let invoke = |action| success(finish(tool(action).spawn().unwrap()));
    assert!(
        !tool("watch")
            .env("PATH", "")
            .output()
            .unwrap()
            .status
            .success()
    );
    invoke("watch");
    for _ in 0..6 {
        invoke("watch");
    }
    assert_eq!(fs::read_to_string(&queue).unwrap().lines().count(), 1);
    invoke("dismiss");
    invoke("watch");
    assert!(
        run.cli(&["read", "--session", "expiry"])
            .contains("precedence")
    );
    run.cli(&ADVANCE);
    run.cli(&["daemon", "restart"]);
    invoke("watch");
    assert!(invoke("receive").contains("resume"));
    assert_eq!(invoke("receive"), "");
    let messages = fs::read_to_string(queue).unwrap();
    assert_eq!(messages.lines().count(), 2);
    assert!(!messages.contains("session.ts"));
}

#[test]
fn group_commands_require_a_scope_and_never_fall_back_to_local_execution() {
    let run = Run::new();
    let help = run.cli(&["--help"]);
    assert!(help.contains("Plain names are personal") && help.contains("org/123/name"));
    assert!(help.contains("organisation owner") && help.contains("Accepted members"));
    for usage in [
        "run --local",
        "run --workspace",
        "create-group",
        "resolve-group",
    ] {
        assert!(help.contains(usage));
    }
    for args in [
        &["run", "build", "--", "/bin/true"][..],
        &["run", "--local", "build", "--limit", "0", "--", "/bin/true"],
        &["run", "--local", "build", "--limit", "2"],
        &["run", "--workspace", "build", "--"],
        &[
            "run",
            "--workspace",
            "build",
            "--limit",
            "2",
            "--",
            "/bin/true",
        ],
        &["groups"],
        &["groups", "--local", "--workspace"],
        &[
            "create-group",
            "build",
            "--limit",
            "2",
            "--session",
            "login",
        ],
        &["resolve-group", "build", &"ab".repeat(16)],
    ] {
        assert!(!finish(run.start(args)).status.success(), "{args:?}");
    }
    assert!(!run.home.exists());
    let marker = run.parent.path().join("started");
    let failed = run
        .command(&["run", "--workspace", "deploy", "--", "/usr/bin/touch"])
        .arg(&marker)
        .env_remove("SUBSTATE_FIXTURE")
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("--repository"));
    assert!(!marker.exists() && !run.home.join("daemon.sock").exists());
    let offline = run
        .command(&["groups", "--workspace"])
        .env_remove("SUBSTATE_FIXTURE")
        .output()
        .unwrap();
    assert!(!offline.status.success());
    assert!(String::from_utf8_lossy(&offline.stderr).contains("substate login"));
}

#[test]
fn status_watch_requires_one_named_key_and_a_registered_live_session() {
    let run = Run::new();
    assert!(
        run.cli(&["--help"])
            .contains("watch KEY --session NAME --json")
    );
    for (args, reason) in [
        // The old listener spelling must not turn into a JSON viewer.
        (
            &["wait", "test/login", "--session", "login", "--json"][..],
            "substate watch [KEY ...] --session NAME",
        ),
        (&["watch", "--json", "--session", "login"], "usage:"),
        (
            &["watch", "test/*", "--session", "login", "--json"],
            "invalid key",
        ),
        (
            &["watch", "lease/build", "--json", "--session", "login"],
            "named status",
        ),
        (
            &["watch", "test/login", "--session", "login", "--json"],
            "live worktree",
        ),
    ] {
        let output = finish(run.start(args));
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains(reason));
    }
    assert!(!run.home.exists());
}

#[test]
fn set_commit_rejects_bad_ids_and_duplicates_before_daemon_start() {
    let run = Run::new();
    let help = run.cli(&["--help"]);
    assert!(help.contains("substate set KEY STATUS [--commit ID]"));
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
fn resource_help_and_take_rejection_direct_capacity_changes_to_creation() {
    let run = Run::new();
    let help = run.cli(&["--help"]);
    assert!(
        help.contains("substate create-resource NAME [--slots N] [--detail TEXT] --session NAME")
    );
    assert!(help.contains("substate take NAME [--wait] [--term SECONDS] --session NAME"));
    let output = finish(run.start(&["take", "sim", "--slots", "2", "--session", "login"]));
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("substate create-resource"));
    assert!(!run.home.exists());
}

#[test]
fn repository_cli_requires_a_session_and_explicit_claim_key() {
    let run = Run::new();
    for args in [
        &["state"][..],
        &["take", "--session", "login"],
        &["release", "--session", "login"],
        &["take", "", "--session", "login"],
        &["state", "bad\nkey", "--session", "login"],
        &["state", "a", "b", "--session", "login"],
    ] {
        assert!(!finish(run.start(args)).status.success());
    }
    assert!(!run.home.exists());
    for operation in ["state", "take", "release"] {
        let output = finish(run.start(&[operation, "branch/main/health", "--session", "login"]));
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("repository service unavailable"));
    }
}

#[test]
fn public_commands_never_start_the_daemon_or_create_a_session() {
    let run = Run::new();
    for verb in ["watch", "preview", "status"] {
        let output = run
            .command(&["public", verb, "--session", "login"])
            .env_remove("SUBSTATE_FIXTURE")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
    assert_eq!(run.cli(&STATUS), "stopped\n");
    assert!(!run.home.join("live.json").exists());
    let preview = run
        .command(&["public", "preview", "--session", "login"])
        .output()
        .unwrap();
    assert!(!preview.status.success());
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
    assert!(login(&["--local", "8443"]).contains("usage"));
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
    assert!(run.cli(&["--help"]).contains("substate skills install"));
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
    assert!(user.join(".claude/skills/substate/SKILL.md").is_file());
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
    let codex = user.join(".agents/skills/substate");
    let claude = user.join(".claude/skills/substate");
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
    assert!(user.join(".agents/skills/substate/SKILL.md").is_file());
    assert!(!user.join(".claude").exists());
    assert!(!user.join(".codex").exists());
    let file = custom.join("skills/substate/SKILL.md");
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
        let folder = other.join("skills/substate");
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
    let help = run.cli(&["--help"]);
    assert!(help.contains("--title TEXT") && help.contains("--repository-name LABEL"));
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

fn reply_to_start(socket: &UnixListener, success: bool) {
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
    cmd.env_clear()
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
        cmd.args(["--title", "secret"]);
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
    let child = session_command(home.path(), "read").spawn().unwrap();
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
fn checks_validate_revision_and_require_live_registration_before_output() {
    let run = Run::new();
    let sha = "a".repeat(40);
    for (args, reason) in [
        (
            vec!["checks", "abc", "--json", "--session", "tester"],
            "full lowercase commit",
        ),
        (
            vec!["checks", &sha, "--session", "tester", "--json"],
            "live worktree",
        ),
        (
            vec!["checks", &sha, "--watch", "--json", "--session", "tester"],
            "live worktree",
        ),
        (
            vec!["checks", &sha, "--watch", "--json"],
            "usage: substate checks",
        ),
    ] {
        let result = finish(run.start(&args));
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains(reason));
    }
}
