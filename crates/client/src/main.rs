//! Single Unix client and on-demand daemon.
mod args;
mod codex;
mod daemon;
mod git_setup;
mod groups;
mod live;
mod local_groups;
mod public;
mod runtime;
mod skills;
mod state;
mod trace;
mod update;

use runtime::Home;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::getppid;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use substate_client::{fixture::Scenario, report::Report};
use substate_protocol::analytics::{Command, Completion};
use substate_protocol::{SessionId, diagnostics::Event, github, keys};

const HELP: &str = "\
Substate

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
  substate run --workspace NAME -- CMD [ARG ...]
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
  substate wait [KEY ...] --session NAME
      Wait for a status change or a regular wake.
  substate peek --session NAME     Print its position without consuming the wake
  substate read --session NAME     Print pending wakes now, or exit silently
  substate state [KEY] --session NAME
      List statuses and reservations, or inspect a key and its full commit ID.
      GitHub reports branch/BRANCH/health and push/SHA when available.
  substate set KEY STATUS [--commit ID] [--if-version N] [--detail TEXT]
      [--link URL] [--paths PATH,...] --session NAME
      Create or update a named status other sessions can wait for.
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
  substate end --session NAME      Retire the registration and cancel its wait
  substate fixture advance         Observe the next edit in the shared fixture
  substate codex watch|receive|dismiss --session NAME
  substate daemon status|stop|restart|diagnostics
  substate --version               Print the installed client version
  substate report [FILE ...]
      Summarise local diagnostics, or the named timelines and totals

Run substate login in each repository. The client creates ~/.substate
privately. Set SUBSTATE_HOME to use a different absolute directory. If your
operator supplied a configured home, skip login.

Run substate start --session login to begin reporting tracked paths, ranges
and Git metadata. Use the same home and a different name in each linked
worktree. End a session only when explicitly retiring it.
At login, confirm the repository in the browser or create one. A short
name from the remote may be suggested. Linked worktrees share a pairing.

Hosted login, start, read, wait and end send the command name and success
or failure to PostHog EU via Substate. Set SUBSTATE_ANALYTICS=0 to opt out.
Local diagnostics stay on this computer.

For a scripted run, set SUBSTATE_FIXTURE=login and point SUBSTATE_HOME
to a new private absolute directory.
Start login, billing and expiry, then run fixture advance three times.
Wait once each for login and expiry. Advance again and wait for expiry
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

#[derive(Serialize, Deserialize)]
enum Reply {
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
        return Err(io::Error::other(
            "daemon disconnected before completing the request",
        ));
    }
    Ok(serde_json::from_slice(&frame)?)
}

fn exchange(stream: UnixStream, request: Request, mut out: impl Write) -> io::Result<()> {
    let caller = getppid();
    send(&stream, &request)?;
    let blocking = matches!(request, Request::Session { action, .. } if action.blocks());
    let mut reader = BufReader::new(&stream);
    loop {
        if blocking {
            // A tool can disappear without killing its wait subprocess. Close
            // the subscription on reparenting, even if no wake ever arrives.
            let mut fds = [PollFd::new(&stream, PollFlags::IN)];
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
        match read_reply(&mut reader)? {
            Reply::Advice(_) => return Err(io::Error::other("unexpected advice position")),
            Reply::CheckActivity if blocking => send(&stream, &Request::Active)?,
            Reply::CheckActivity => return Err(io::Error::other("unexpected activity check")),
            Reply::Done => return Ok(()),
            Reply::Error(message) => return Err(io::Error::other(message)),
            Reply::Text(text) => return out.write_all(text.as_bytes()),
            Reply::Wake(text) => {
                out.write_all(text.as_bytes())?;
                out.flush()?;
                send(&stream, &Request::Printed)?;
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
        .map_err(|_| io::Error::other("another login or daemon is using this home"))?;
    let mut out = io::stdout().lock();
    substate_client::remote::pair(home.path(), repository, &root, local, &mut out)
        .map_err(io::Error::other)?;
    writeln!(
        out,
        "Paired. To report tracked paths, ranges and Git metadata, run substate start --session login."
    )
}

fn run(args: &[&str]) -> io::Result<()> {
    let request = match args {
        [] | ["-h" | "--help"] => return writeln!(io::stdout(), "{HELP}"),
        ["--version"] => return writeln!(io::stdout(), "substate {}", env!("CARGO_PKG_VERSION")),
        ["update"] => return update::run(),
        ["--update-protocol"] => return writeln!(io::stdout(), "{}", update::PROTOCOL),
        ["skills", words @ ..] => return skills::run(words),
        ["login", words @ ..] => return login(words),
        ["groups" | "create-group" | "resolve-group", ..] => return groups::manage(args),
        ["report", files @ ..] => return report(files),
        ["codex", action, "--session", name] => return codex::run(&Home::private()?, action, name),
        ["public", words @ .., "--session", name] => return public::run(words, name),
        ["--serve"] => {
            rustix::process::setsid()?;
            return daemon::run(Home::base()?);
        }
        ["start", ..] | [.., "--session", _] => {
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
    let home = Home::private()?;
    let restart = args == ["daemon", "restart"];
    if restart && let Some(stream) = home.client(false)? {
        exchange(stream, Request::Stop, io::sink())?;
    }
    let start = restart
        || !matches!(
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
            Action::Read => Some(Command::Read),
            Action::Wait | Action::Keys(keys::Operation::Subscribe { .. }) => Some(Command::Wait),
            Action::End => Some(Command::End),
            _ => None,
        },
        _ => None,
    };
    match home.client(start)? {
        Some(stream) => {
            let result = exchange(stream, request, io::stdout().lock());
            if let Some(command) = command {
                substate_client::remote::record_usage(
                    home.path(),
                    Completion {
                        command,
                        success: result.is_ok(),
                    },
                );
            }
            result
        }
        None => writeln!(io::stdout(), "stopped"),
    }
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
