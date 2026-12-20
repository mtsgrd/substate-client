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
mod local_groups;
mod public;
mod roles;
mod routing;
mod runtime;
mod skills;
mod state;
mod trace;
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
use substate_protocol::{SessionId, diagnostics::Event, github, keys};

const HELP: &str = "\
Substate

  substate start                   Watch this checkout, using its own session
      With no pairing or configured service, work stays in memory on this machine.
      In a paired repository, report tracked paths, ranges and Git metadata.
  substate coverage [apply|--uncovered] [--json] [--session NAME]
  substate presence [--json] [--session NAME]
  substate hints edit [--no-open]   Edit instructions in this checkout
  substate hints list
  substate hints show|validate|history role/NAME|event/NAME
  substate role templates|list
  substate role create NAME --from TEMPLATE
  substate role show|validate|remove NAME
  substate role join|leave|members|claim|watch NAME --session SESSION
  substate role renew|complete|release NAME TOKEN --session SESSION
  substate routing watch|unwatch|mute|unmute SOURCE PATTERN --session NAME
  substate routing list --session NAME
  substate why SOURCE KEY --session NAME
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
  substate end                     Retire this checkout’s default session
  substate login                   Pair this Git worktree with your personal workspace
  substate login --local PORT --cert FILE
      Pair with a local HTTPS test service using its pinned certificate.
  substate update                  Verify the latest release and keep a rollback copy
      Listeners stay connected. Active jobs or incompatibility stage substate.next.
  substate skills install          Install or update the bundled Codex and Claude Code guides
  substate skills uninstall        Remove unchanged bundled guides, including earlier versions
      Both commands preserve personal edits and need no login.
  substate run --local NAME [--limit N] -- CMD [ARG ...]
      Limit jobs on this computer across checkouts, offline and without login.
      Supply --limit on first use unless a personal default is configured.
  substate create-group NAME --limit N [--detail TEXT]
      Create a workspace group before using it. Plain names are personal.
      Only the organisation owner can create a shared group such as
      org/123/name. Replace 123 with the organisation ID.
  substate run --workspace NAME --repository OWNER/REPO --personal -- CMD [ARG ...]
  substate run --workspace org/ID/NAME --repository OWNER/REPO -- CMD [ARG ...]
      Match the tracking remote or origin. Ask if either scope is unclear.
      Wait for a slot, then run CMD locally. Command arguments stay private.
      Accepted members can run jobs using the full name, e.g. org/123/name.
  substate groups --local
  substate groups --workspace
      List groups, limits and jobs in the selected scope.
  substate resolve-group NAME JOB --confirm-stopped
      Free an uncertain workspace slot only after verifying the job stopped.
      Shared jobs require the organisation owner to confirm.
  substate start --session NAME [--title TEXT] [--repository-name LABEL]
      Register the worktree. Only your personal dashboard receives these labels.
      Compare against the selected remote's default branch or local main if
      there are no remotes. With several remotes, choose one first with
      git config --local substate.remote NAME.
      The repository defaults to owner/repository from a supported Git remote.
      A title is optional. Your local session name stays on this machine.
      Repeat start to edit labels. Omit a flag to keep its value or pass \"\" to
      clear it. An empty repository name also disables automatic naming.
  substate watch [KEY ...] --session NAME
      Watch for a status change or a regular wake. Exits after one.
      Older scripts can still use wait as a temporary alias for this listener.
  substate peek --session NAME     Print its position without consuming the wake
  substate read --session NAME     Print pending wakes now, or exit silently
  substate read KEY --session NAME --json
      Read a status or private application value without consuming advice.
  substate write app/KEY [--if-version N] --session NAME --json
      Read one non-null JSON value from stdin. Use version 0 for creation.
  substate delete app/KEY [--if-version N] --session NAME --json
      Remove a value and retain its version. Recreate using the returned version.
  substate checks FULL_SHA [--watch] --json --session NAME
      Read checks for one exact revision. With --watch print the initial
      snapshot and changes as JSON Lines. Requires a configured workspace.
  substate watch KEY --session NAME --json
      With --json, follow one status or app/ value without changing what the
      session watches. Print the current
      value (null if absent) and newer versions as JSON Lines. Reads poll
      independently of advice. Intermediate versions can be skipped.
  substate watch-file RELPATH [--session NAME] --json
      Follow edits in other local worktrees. Print peer ranges in base lines
      and a count of unplaced peers on startup and each change (JSON Lines).
  substate state [KEY] --session NAME
      List statuses and reservations, or inspect a key and its full commit ID.
      GitHub reports branch/BRANCH/health and push/SHA when available.
  substate set KEY STATUS [--commit ID] [--if-version N] [--detail TEXT]
      [--link URL] [--paths PATH,...] [--session NAME]
      Create or update a named status other sessions can watch.
      Use running, ready, failed or a custom value. Supply a hexadecimal
      commit ID or omit it to clear the association. GitHub checks are read-only.
  substate create-resource NAME [--slots N] [--detail TEXT] --session NAME
      Create a resource before reserving it. Starts with one free slot by default.
  substate take NAME [--wait] [--term SECONDS] --session NAME
      Reserve a slot on an existing resource. Use --wait to join the queue
      when full. Inspect the resource with state lease/NAME.
  substate release NAME --session NAME
      Release a slot or leave its queue. Use branch/main/health with take or
      release to volunteer for a failing build or give up the fix.
  substate public status|preview|leave|watch --session NAME
  substate public join TICKET [--identify] --session NAME
  substate public mute HANDLE|report HANDLE --session NAME
      Preview sharing for this registered worktree before joining. Public
      matches are advisory. Watch them separately from private wakes.
  substate end --session NAME      Retire the registration and cancel its watch
  substate fixture advance         Observe the next edit in the shared fixture
  substate codex watch|receive|dismiss --session NAME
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
    Peek,
    Codex,
    End,
    Repository(github::Operation),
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
    PublicRegistration {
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
    },
    Reminder {
        id: SessionId,
        position: u64,
        event: Event,
    },
    Active,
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
    CheckActivity,
    Advice(Option<u64>),
    Wake(String),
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
            Reply::CheckActivity if replies.blocking => continue,
            Reply::CheckActivity => return Err(io::Error::other("unexpected activity check")),
            Reply::Done => return Ok(()),
            Reply::Error(message) => return Err(io::Error::other(message)),
            Reply::Text(text) => return out.write_all(text.as_bytes()),
            Reply::Wake(text) => {
                out.write_all(text.as_bytes())?;
                out.flush()?;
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
        ["checks", commit, flags @ .., "--json", "--session", name]
        | ["checks", commit, flags @ .., "--session", name, "--json"]
            if matches!(flags, [] | ["--watch"]) =>
        {
            watch::checks(commit, name, !flags.is_empty())
        }
        ["checks", ..] => Err(io::Error::other(
            "usage: substate checks FULL_SHA [--watch] --json --session NAME",
        )),
        ["watch-file", path, "--json"] => watch::file(path, &identity::default_session()?.0),
        ["watch-file", path, "--session", name, "--json"]
        | ["watch-file", path, "--json", "--session", name] => watch::file(path, name),
        ["watch-file", ..] => Err(io::Error::other(
            "usage: substate watch-file RELPATH [--session NAME] --json",
        )),
        ["watch", key, "--session", name, "--json"]
        | ["watch", key, "--json", "--session", name] => watch::run(key, name),
        _ => Err(io::Error::other(
            "usage: substate watch KEY --session NAME --json",
        )),
    }
}

fn run(args: &[&str]) -> io::Result<()> {
    let request = match args {
        [] | ["-h" | "--help"] => return writeln!(io::stdout(), "{HELP}"),
        ["--version"] => return writeln!(io::stdout(), "substate {}", env!("CARGO_PKG_VERSION")),
        ["coverage" | "presence", ..] => return roles::coverage(args),
        ["hints", words @ ..] => return hints::run(words),
        ["role", words @ ..] => return roles::run(words),
        ["routing" | "why", ..] => return routing::run(args),
        ["discover", options @ ..] => return discovery::run(options),
        ["update"] => return update::run(),
        ["--update-protocol"] => return writeln!(io::stdout(), "{}", update::PROTOCOL),
        ["skills", words @ ..] => return skills::run(words),
        ["login", words @ ..] => return login(words),
        ["groups" | "create-group" | "resolve-group", ..] => return groups::manage(args),
        ["report", files @ ..] => return report(files),
        ["codex", action, "--session", name] => return codex::run(&Home::private()?, action, name),
        ["read", key, "--session", name, "--json"] | ["read", key, "--json", "--session", name] => {
            return watch::read(key, name);
        }
        [
            verb @ ("write" | "delete"),
            key,
            flags @ ..,
            "--session",
            name,
            "--json",
        ] => {
            return watch::change(verb, key, flags, name);
        }
        ["write" | "delete", ..] => {
            return Err(io::Error::other(
                "usage: substate write|delete app/KEY [--if-version N] --session NAME --json",
            ));
        }
        ["watch-file" | "checks", ..] => return watch_command(args),
        // With --json a watch only reads. Without it, it is the session's listener.
        ["watch", ..] if args.contains(&"--json") => return watch_command(args),
        ["public", words @ .., "--session", name] => return public::run(words, name),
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
        ["start" | "set", ..] | ["read" | "watch" | "end"] | [.., "--session", _] => {
            let (action, id) = args::session(args)?;
            let fixture = fixture_mode()?;
            if fixture {
                Scenario::login().actor(&id).map_err(io::Error::other)?;
            }
            Request::Session {
                guard: None,
                fixture,
                action,
                id,
                dir: std::env::current_dir()?,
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
    let checkout_command = matches!(args, ["read" | "watch" | "end"])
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
    if let [verb, job, command @ ..] = args.as_slice()
        && verb == "--local-exec"
        && !command.is_empty()
    {
        let job = job
            .to_str()
            .ok_or_else(|| io::Error::other("invalid local job"))?;
        let _job = update::job()?;
        return local_groups::execute(job, command).map_err(io::Error::other);
    }
    let (options, command) = if args.first().is_some_and(|arg| arg == "run") {
        let sep = args
            .iter()
            .position(|arg| arg == "--")
            .ok_or_else(|| io::Error::other(HELP))?;
        (&args[..sep], &args[sep + 1..])
    } else {
        (&args[..], &[][..])
    };
    let mut words = options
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
    // Keep pre-0.4 agent instructions working without changing JSON viewers,
    // key names, or the arguments passed to child commands.
    if words.first() == Some(&"wait") && !words.contains(&"--json") {
        words[0] = "watch";
    }
    run(&words).map(|()| 0)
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
