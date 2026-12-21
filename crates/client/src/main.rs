//! Single Unix client and on-demand daemon.
mod args;
mod codex;
mod daemon;
mod discovery;
mod git_setup;
mod groups;
mod hints;
mod identity;
mod listener;
mod live;
mod registration;
mod roles;
mod runtime;
mod skills;
mod state;
mod trace;
mod tracking;
mod update;
mod watch;

use runtime::Home;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::getppid;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use substate_client::{fixture::Scenario, report::Report};
use substate_protocol::analytics::{Command, Completion};
use substate_protocol::{SessionId, diagnostics::Event, keys};

const HELP: &str = "\
Substate

  substate track                   The user wants Substate in this repository
  substate ignore                  The user doesn't, for now; substate track undoes it
      Start asks for one of these first in a repository that is neither.
  substate start                   Watch this checkout, using its own session
      With no pairing or configured service, work stays in memory on this machine.
      In a paired repository, report tracked paths, ranges and Git metadata.
  substate hints edit [--no-open]   Edit instructions in this checkout
  substate hints list
  substate hints show|validate|history event/NAME
  substate role NAME --key KEY [--is VALUE] --session SESSION
      Define a role in the store: one listening session gets each piece of its work.
      A piece lasts while KEY holds the value it was given for. --remove deletes it.
  substate watch --role NAME --session SESSION
      Wait for this session's work in the role, print it as JSON and exit.
  substate role release NAME --session SESSION   Hand the work back to another session
  substate discover [--json]       Inspect Actions jobs and package scripts at HEAD
  substate discover --propose [--json]   Suggest status reports from committed publishers
  substate discover --review [--json]    Validate the plan JSON on stdin against HEAD
  substate discover --publish --if-version N --session NAME --json
      Submit the reviewed plan on stdin for dashboard approval. Use 0 for a new proposal.
  substate discover --preview --session NAME [--json]
      Read live statuses for the plan on stdin. No changes or subscriptions.
  substate discover --bazel PATH [--json]
      Run Bazel query in a trusted checkout. List test targets affected by a repo-relative file.
      Add --bind NODE KEY to read a result for an affected node. Use --watch to follow it.
  substate discover --check [--watch] [--session NAME] [--json]
      Read suggested status keys from your workspace and compare their commits to HEAD.
  substate discover --bind NODE KEY [--bind NODE KEY ...] [--watch] [--session NAME] [--json]
      Read named statuses and their downstream dependencies. Watch for version changes.
  substate discover --upstream ID [--json]
  substate discover --downstream ID [--json]
      Trace dependencies or dependents using a node ID from discover --json.
  substate read                    Show pending advice for this checkout
  substate watch                   Watch for advice or a regular wake
      In Codex Desktop it queues one reminder in the thread after a turn
      instead. Run substate watch --now to read what it announced.
  substate end                     Retire this checkout’s default session
  substate login                   Pair this Git worktree with your personal workspace
  substate login --local PORT --cert FILE
      Pair with a local HTTPS test service using its pinned certificate.
  substate update                  Verify the latest release and keep a rollback copy
      Listeners stay connected. Active jobs or incompatibility stage substate.next.
  substate skills install          Install or update the bundled Codex and Claude Code guides
  substate skills uninstall        Remove unchanged bundled guides, including earlier versions
      Both commands preserve personal edits and need no login.
  substate run --queue NAME --limit N -- CMD [ARG ...]
      Wait for a slot in this repository's queue NAME, then run CMD here.
      The first run creates the queue; N replaces its limit. Command
      arguments stay private. The key substate/queues/NAME holds the
      limit and the running, waiting and uncertain jobs.
  substate run --queue NAME --clear JOB
      Free an uncertain job's slot only after verifying it stopped.
      The store's owner or the job's own runner can clear it.
  substate start --session NAME [--title TEXT] [--repository-name LABEL]
      Register the worktree. Only your personal dashboard receives these labels.
      Compare against the selected remote's default branch or local main if
      there are no remotes. With several remotes, choose one first with
      git config --local substate.remote NAME.
      The repository defaults to owner/repository from a supported Git remote.
      A title is optional. Your local session name stays on this machine.
      Repeat start to edit labels. Omit a flag to keep its value or pass \"\" to
      clear it. An empty repository name also disables automatic naming.
  substate watch [KEY ...] --session NAME [--json]
      Wait for a change to any of these keys, or a wake, and exit after one.
      A name ending in / covers every key under it. Substate remembers what
      this session has been told: the first watch of a key says what it
      already holds, and a change made between watches is told by the next.
      Run it again to keep watching. With --json print each changed key as
      one line with its value and version, and anything else as a wake.
  substate read KEY --session NAME [--json]
      Read a key: its value, version, commit and who set it.
  substate keys [PREFIX] --session NAME
      List the keys people set, or every key under PREFIX, such as
      substate/ for what Substate knows: sessions, roles and, with GitHub,
      substate/heads/BRANCH, substate/health/BRANCH and substate/checks/NAME.
  substate watch-file RELPATH [--session NAME] --json
      Follow edits in other local worktrees. Print peer ranges in base lines
      and a count of unplaced peers on startup and each change (JSON Lines).
  substate set KEY VALUE [--commit ID] [--if-version N] [--detail TEXT]
      [--link URL] [--paths PATH,...] [--session NAME] [--json]
      Set a key other sessions can read and watch. VALUE is a word such as
      running, ready or failed, or any JSON: a number, a list or an object.
      Use - to take JSON from standard input and null to clear the key, which
      keeps its version. Use --if-version 0 to create only. Supply a
      hexadecimal commit ID or omit it to clear the association. With --json
      and a session, print the saved value and its version. GitHub checks
      are read-only.
  substate rule KEY --all KEY ... --is VALUE --session NAME
      Derive KEY from others. It holds true while every key named holds
      VALUE for the same commit, and false otherwise, and its watchers are
      told when that changes. A name ending in / covers every key under it.
  substate rule KEY --remove --session NAME
      Remove the rule and clear the key.
  substate end --session NAME      Retire the registration and cancel its watch
  substate fixture advance         Observe the next edit in the shared fixture
  substate daemon status|stop|restart|diagnostics
  substate --version               Print the installed client version
  substate report [FILE ...]
      Summarise local diagnostics, or the named timelines and totals

For hosted use, run substate login in each repository. The client creates ~/.substate
privately. Set SUBSTATE_HOME to use a different absolute directory. If your
operator supplied a configured home, skip login.

Run substate start --session login to begin reporting tracked paths, ranges
and Git metadata. Use the same home and a different name in each linked
worktree. End a session only when explicitly retiring it.
At login, confirm the repository in the browser or create one. A short
name from the remote may be suggested. Linked worktrees share a pairing.

Hosted login, start and end send the command name, success or failure and
an ID that names no account to PostHog EU via Substate. Set SUBSTATE_ANALYTICS=0
to opt out.
Local diagnostics stay on this computer.

For a scripted run, set SUBSTATE_FIXTURE=login and point SUBSTATE_HOME
to a new private absolute directory.
Start login, billing and expiry, then run fixture advance three times.
Watch once each for login and expiry. Advance again and watch for expiry
to see the clearance. No Git checkout or external service is used.";

// Private socket commands. Registration and advice stay in the shared types.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
enum Action {
    Start,
    StartWith(args::Labels),
    Wait,
    Read,
    Codex,
    End,
    Keys(keys::Operation),
}

#[derive(Serialize, Deserialize)]
enum Request {
    Observe {
        graph: bool,
        id: SessionId,
        guard: SessionId,
        checkout: (PathBuf, substate_protocol::RepositoryId),
    },
    LocalStatus {
        id: SessionId,
        guard: SessionId,
        checkout: (PathBuf, substate_protocol::RepositoryId),
        key: String,
    },
    FileView {
        id: SessionId,
        checkout: (PathBuf, substate_protocol::RepositoryId),
        guard: SessionId,
        path: String,
    },
    WatchStatus(SessionId),
    // The wire name predates the command it once served.
    #[serde(rename = "PublicRegistration")]
    Registration {
        id: SessionId,
        checkout: (PathBuf, substate_protocol::RepositoryId),
    },
    Session {
        #[serde(default)]
        guard: Option<SessionId>,
        fixture: bool,
        action: Action,
        id: SessionId,
        dir: PathBuf,
        /// Answer a wake as the keys that changed, for `watch --json`.
        #[serde(default)]
        json: bool,
    },
    Reminder {
        id: SessionId,
        position: u64,
        event: Event,
    },
    Printed,
    Advance,
    Compatibility,
    Status,
    Stop,
    Diagnostics,
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileView {
    ranges: Vec<Vec<[u32; 2]>>,
    unplaced: usize,
}

#[derive(Serialize, Deserialize)]
enum Reply {
    FileView(FileView),
    Done,
    Text(String),
    Advice(Option<u64>),
    Wake(String),
    /// A wake for `watch --json`: the keys to print, and whether the text
    /// says anything more.
    Changed {
        keys: Vec<String>,
        other: bool,
        text: String,
    },
    Error(String),
}

fn send(mut stream: &UnixStream, value: &impl Serialize) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    frame.push(b'\n');
    stream.write_all(&frame)
}

fn read_reply(reader: &mut impl BufRead) -> io::Result<Reply> {
    let mut frame = vec![];
    reader.take(1024 * 1024).read_until(b'\n', &mut frame)?;
    if !frame.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "daemon disconnected before completing the request",
        ));
    }
    Ok(serde_json::from_slice(&frame)?)
}

fn exchange(stream: UnixStream, request: Request, out: impl Write) -> io::Result<()> {
    communicate(stream, request, None, out)
}

fn communicate(
    stream: UnixStream,
    request: Request,
    home: Option<&Home>,
    mut out: impl Write,
) -> io::Result<()> {
    let caller = getppid();
    let name = match &request {
        Request::Session { id, .. } => Some(id.0.clone()),
        _ => None,
    };
    let mut replies = listener::Replies::open(stream, request, home)?;
    loop {
        if replies.blocking && !replies.buffered() {
            // A tool can disappear without killing its wait subprocess. Close
            // the subscription on reparenting, even if no wake ever arrives.
            let mut fds = [PollFd::new(replies.stream(), PollFlags::IN)];
            let timeout = Timespec {
                tv_sec: 1,
                tv_nsec: 0,
            };
            loop {
                let ready = poll(&mut fds, Some(&timeout))?;
                if getppid() != caller {
                    return Err(io::Error::other("wait caller exited"));
                }
                if ready != 0 {
                    break;
                }
            }
        }
        let Some(reply) = replies.next()? else {
            continue;
        };
        match reply {
            Reply::FileView(_) => return Err(io::Error::other("unexpected file view")),
            Reply::Advice(_) => return Err(io::Error::other("unexpected advice position")),
            Reply::Done => return Ok(()),
            Reply::Error(message) => return Err(io::Error::other(message)),
            Reply::Text(text) => return out.write_all(text.as_bytes()),
            Reply::Wake(text) => {
                out.write_all(text.as_bytes())?;
                out.flush()?;
                replies.printed()?;
            }
            Reply::Changed { keys, other, text } => {
                let name = name.as_deref().ok_or_else(|| io::Error::other(HELP))?;
                watch::changed(name, &keys, other.then_some(&text), &mut out)?;
                replies.printed()?;
            }
        }
    }
}

/// Called by a local tool adapter with what became of its notification.
/// Losing this diagnostic must not turn a successful enqueue into a retry.
fn reminder(name: &str, position: u64, event: Event) -> io::Result<()> {
    if let Some(stream) = Home::private()?.client(false)? {
        exchange(
            stream,
            Request::Reminder {
                id: SessionId(name.to_owned()),
                position,
                event,
            },
            io::sink(),
        )?;
    }
    Ok(())
}

fn fixture_mode() -> io::Result<bool> {
    match std::env::var("SUBSTATE_FIXTURE") {
        Ok(value) if value == "login" => Ok(true),
        Err(std::env::VarError::NotPresent) => Ok(false),
        _ => Err(io::Error::other("expected SUBSTATE_FIXTURE=login")),
    }
}

/// Read files only. A stopped daemon or service still has a report.
fn report(files: &[&str]) -> io::Result<()> {
    let mut report = Report::default();
    if files.is_empty() {
        let home = Home::private()?;
        // Each timeline segment before the one that continues it.
        for name in [
            "timeline.previous.jsonl",
            "timeline.jsonl",
            "service-totals.previous.json",
            "service-totals.json",
        ] {
            match std::fs::read_to_string(home.path().join(name)) {
                Ok(text) => report.add(&text),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    for file in files {
        report.add(&std::fs::read_to_string(file)?);
    }
    write!(io::stdout(), "{report}")
}

fn login(words: &[&str]) -> io::Result<()> {
    let local = match words {
        [] => None,
        ["--local", port, "--cert", path] => Some((
            port.parse::<u16>()
                .ok()
                .filter(|n| *n != 0)
                .ok_or_else(|| io::Error::other("expected a local port from 1 to 65535"))?,
            std::path::Path::new(path),
        )),
        _ => {
            return Err(io::Error::other(
                "usage: substate login [--local PORT --cert FILE]",
            ));
        }
    };
    if fixture_mode()? {
        return Err(io::Error::other("login requires a live worktree"));
    }
    let (root, repository) =
        git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
    let home = Home::base()?;
    if home.path().canonicalize()?.starts_with(&root) {
        return Err(io::Error::other(
            "choose a private SUBSTATE_HOME outside the worktree",
        ));
    }
    let home = home.for_repository(&repository)?;
    let lock = home.lock_file("daemon.lock")?;
    lock.try_lock()
        .map_err(|_| io::Error::other("another login or daemon is using this home. Run substate daemon stop in each active local repository before login"))?;
    let mut out = io::stdout().lock();
    substate_client::remote::pair(home.path(), repository, &root, local, &mut out)
        .map_err(io::Error::other)?;
    writeln!(
        out,
        "Paired. To report tracked paths, ranges and Git metadata, run substate start --session login."
    )
}

fn watch_command(args: &[&str]) -> io::Result<()> {
    match args {
        ["watch-file", path, "--json"] => watch::file(path, &identity::default_session()?.0),
        ["watch-file", path, "--session", name, "--json"]
        | ["watch-file", path, "--json", "--session", name] => watch::file(path, name),
        _ => Err(io::Error::other(
            "usage: substate watch-file RELPATH [--session NAME] --json",
        )),
    }
}

fn run(args: &[&str]) -> io::Result<()> {
    // `watch --json` is the same listener. It prints what changed as JSON.
    let json = args.first() == Some(&"watch") && args.contains(&"--json");
    let plain: Vec<&str> = args
        .iter()
        .copied()
        .filter(|arg| *arg != "--json")
        .collect();
    let args = if json { &plain[..] } else { args };
    if !json && codex::intercept(args)? {
        return Ok(());
    }
    let request = match args {
        [] | ["-h" | "--help"] => return writeln!(io::stdout(), "{HELP}"),
        ["--version"] => return writeln!(io::stdout(), "substate {}", env!("CARGO_PKG_VERSION")),
        ["hints", words @ ..] => return hints::run(words),
        ["role", words @ ..] => return roles::run(words),
        ["watch", "--role", name, "--session", session] => return roles::watch(name, session),
        ["discover", options @ ..] => return discovery::run(options),
        ["update"] => return update::run(),
        ["--update-protocol"] => return writeln!(io::stdout(), "{}", update::PROTOCOL),
        ["skills", words @ ..] => return skills::run(words),
        ["login", words @ ..] => return login(words),
        ["report", files @ ..] => return report(files),
        ["track"] => return tracking::track(),
        ["ignore"] => return tracking::ignore(),
        ["read", key, "--session", name, "--json"] | ["read", key, "--json", "--session", name] => {
            return watch::read(key, name);
        }
        [words @ .., "--session", name, "--json"] if words.first() == Some(&"set") => {
            return watch::set(words, name);
        }
        ["watch-file", ..] => return watch_command(args),
        ["--serve-local"] => {
            rustix::process::setsid()?;
            let home = Home::base()?.embedded();
            let _guard = home.local_guard()?;
            return daemon::run(home);
        }
        ["--serve"] => {
            rustix::process::setsid()?;
            return daemon::run(Home::base()?);
        }
        ["start" | "set", ..] | ["watch" | "end"] | ["watch", "--now"] | [.., "--session", _] => {
            let (action, id) = args::session(args)?;
            let fixture = fixture_mode()?;
            if action.starts() && !fixture {
                tracking::check()?;
            }
            if fixture {
                Scenario::login().actor(&id).map_err(io::Error::other)?;
            }
            Request::Session {
                guard: None,
                fixture,
                action,
                id,
                dir: std::env::current_dir()?,
                json,
            }
        }
        ["fixture", "advance"] if fixture_mode()? => Request::Advance,
        ["daemon", "status" | "restart"] => Request::Status,
        ["daemon", "stop"] => Request::Stop,
        ["daemon", "diagnostics"] => Request::Diagnostics,
        _ => return Err(io::Error::other(HELP)),
    };
    send_request(args, request)
}

fn send_request(args: &[&str], request: Request) -> io::Result<()> {
    let bare = args == ["start"];
    let home = Home::select(bare)?;
    let checkout_command = matches!(args, ["watch" | "end"] | ["watch", "--now"])
        || matches!(args, ["set", ..]) && !args.contains(&"--session");
    if checkout_command && !home.is_embedded() && !substate_client::remote::configured(home.path())?
    {
        return Err(io::Error::other(
            "run substate start in this checkout first",
        ));
    }
    let start = !matches!(
        request,
        Request::Status | Request::Stop | Request::Diagnostics
    );
    let command = match &request {
        Request::Session {
            fixture: false,
            action,
            ..
        } => match action {
            Action::Start | Action::StartWith(_) => Some(Command::Start),
            Action::End => Some(Command::End),
            _ => None,
        },
        _ => None,
    };
    let client = if args == ["daemon", "restart"] {
        home.restart()?
    } else {
        home.client(start && !(checkout_command && home.is_embedded()))?
    };
    match client {
        Some(stream) => {
            let session = match &request {
                Request::Session { id, .. } if bare => Some(id.clone()),
                _ => None,
            };
            let result = communicate(stream, request, Some(&home), io::stdout().lock());
            if !home.is_embedded()
                && let Some(command) = command
            {
                substate_client::remote::record_usage(
                    home.path(),
                    Completion {
                        command,
                        success: result.is_ok(),
                        install: None,
                    },
                );
            }
            result?;
            if let Some(id) = session {
                started(&home, &id)?;
            }
            Ok(())
        }
        None if checkout_command => Err(io::Error::other(
            "run substate start in this checkout first",
        )),
        None => writeln!(io::stdout(), "stopped"),
    }
}

fn started(home: &Home, id: &SessionId) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let mode = if home.is_embedded() {
        "Local only. Stopping the daemon clears local sessions."
    } else {
        "Reporting tracked paths, ranges and Git metadata to your configured workspace."
    };
    writeln!(out, "Watching this checkout. {mode}")?;
    writeln!(out, "Session: {}", id.0)?;
    writeln!(
        out,
        "Run substate start in another linked worktree to detect overlapping edits."
    )?;
    writeln!(
        out,
        "Use substate read for advice, substate watch to listen, or substate end to finish."
    )?;
    if let Ok(dir) = std::env::current_dir()
        && let Ok((root, _)) = git_setup::discover(&dir)
        && let Some(suggestion) = discovery::suggestion(&root)
    {
        writeln!(out, "{suggestion}")?;
    }
    Ok(())
}

fn dispatch() -> io::Result<i32> {
    // Only Substate's own options are text. Pass the original argv through
    // after the delimiter, including non-UTF-8 paths, flags and empty strings.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Clearing a job runs no command, so it has no delimiter.
    let (options, command) = match args.iter().position(|arg| arg == "--") {
        Some(sep) if args.first().is_some_and(|arg| arg == "run") => {
            (&args[..sep], &args[sep + 1..])
        }
        _ => (&args[..], &[][..]),
    };
    let words = options
        .iter()
        .map(|arg| {
            arg.to_str()
                .ok_or_else(|| io::Error::other("expected UTF-8 options"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    if let ["run", flags @ ..] = words.as_slice() {
        let _job = update::job()?;
        return groups::run(flags, command);
    }
    run(&words)?;
    if let Some(line) = rearm(&words) {
        // Agents act on a wake and forget the listener; say it where they look.
        eprintln!("{line}");
    }
    Ok(0)
}

/// What a watch that just exited says last: the same command, to run again
/// in the background. `watch --now` and `watch-file` don't listen.
fn rearm(words: &[&str]) -> Option<String> {
    match words {
        ["watch", rest @ ..] if rest.first() != Some(&"--now") => Some(format!(
            "This watch has ended. Act on it, then rearm it in the background: substate {}",
            words.join(" ")
        )),
        _ => None,
    }
}

fn main() -> ExitCode {
    match dispatch() {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(e) => {
            eprintln!("substate: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_listening_watch_names_itself_to_rearm_and_a_read_does_not() {
        let line = super::rearm(&["watch", "--role", "fixer", "--session", "a"]).unwrap();
        assert!(line.ends_with("substate watch --role fixer --session a"));
        assert!(super::rearm(&["watch", "--now", "--session", "a"]).is_none());
        assert!(super::rearm(&["watch-file", "src/a.rs", "--json"]).is_none());
    }
}
