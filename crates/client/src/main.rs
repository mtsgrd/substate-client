//! Single Unix client and on-demand daemon.
mod args;
mod base;
mod cli;
mod codex;
mod daemon;
mod discovery;
mod git_setup;
mod groups;
mod hints;
mod identity;
mod listener;
mod live;
mod paint;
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

/// What a refused command line says. clap has checked the shape already, so
/// this is for a combination only a handler can see is wrong.
const HELP: &str = "unexpected arguments. See substate help";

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
        ["hints", words @ ..] => return hints::run(words),
        ["watch", "--role", name, "--session", session] => return roles::watch(name, session),
        ["watch", "--role", name, "--release", "--session", session] => {
            return roles::release(name, session);
        }
        ["discover", options @ ..] => return discovery::run(options),
        ["update"] => return update::run(),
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
            let out = paint::Lines::new(io::stdout().lock(), paint::wanted());
            let result = communicate(stream, request, Some(&home), out);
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
    let mut out = paint::Lines::new(io::stdout().lock(), paint::wanted());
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
        "Run substate watch to listen, or substate end to finish."
    )?;
    if let Ok(dir) = std::env::current_dir()
        && let Ok((root, _)) = git_setup::discover(&dir)
        && let Some(suggestion) = discovery::suggestion(&root)
    {
        writeln!(out, "{suggestion}")?;
    }
    Ok(())
}

/// What the daemon and the updater run, never a person: kept out of help.
fn internal(args: &[OsString]) -> Option<io::Result<()>> {
    let [only] = args else { return None };
    Some(match only.to_str()? {
        "--update-protocol" => writeln!(io::stdout(), "{}", update::PROTOCOL),
        "--serve-local" => (|| {
            rustix::process::setsid()?;
            let home = Home::base()?.embedded();
            let _guard = home.local_guard()?;
            daemon::run(home)
        })(),
        "--serve" => (|| {
            rustix::process::setsid()?;
            daemon::run(Home::base()?)
        })(),
        _ => return None,
    })
}

fn dispatch() -> io::Result<i32> {
    // Pass the original argv through after `run`'s delimiter, including
    // non-UTF-8 paths, flags and empty strings.
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(result) = internal(&args) {
        return result.map(|()| 0);
    }
    // Before parsing, so a refused command line's error follows it too.
    paint::choose(cli::color(&args));
    let cli = match <cli::Cli as clap::Parser>::try_parse_from(
        std::iter::once(OsString::from("substate")).chain(args),
    ) {
        Ok(cli) => cli,
        Err(e) => return Ok(refused(&e)),
    };
    let (words, command) = match cli.parsed() {
        cli::Parsed::Help(text) => {
            write!(io::stdout(), "{text}")?;
            return Ok(0);
        }
        cli::Parsed::Words(words, command) => (words, command),
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    if let ["run", flags @ ..] = words.as_slice() {
        let _job = update::job()?;
        return groups::run(flags, &command);
    }
    run(&words)?;
    if let Some(line) = moved(&words) {
        eprintln!("{}", paint::warning(&line));
    }
    if let Some(line) = rearm(&words) {
        // Agents act on a wake and forget the listener; say it where they look.
        eprintln!("{line}");
    }
    Ok(0)
}

/// What a watch that just exited says last: the same command, to run again
/// in the background. `watch --now` and `watch-file` don't listen.
/// After a session starts or a watch ends, whether the default branch has
/// moved past this checkout. `watch --now` is for scripts, and says nothing.
fn moved(words: &[&str]) -> Option<String> {
    if !matches!(words.first(), Some(&("start" | "watch"))) || words.contains(&"--now") {
        return None;
    }
    let name = match words.iter().position(|word| *word == "--session") {
        Some(at) => (*words.get(at + 1)?).to_owned(),
        None => identity::default_session().ok()?.0,
    };
    base::moved(&name)
}

/// A command line clap refused, or its help or version, as clap says it:
/// painted where a terminal reads it, as zirc's.
fn refused(e: &clap::Error) -> i32 {
    use clap::error::ErrorKind;
    let shown = e.render();
    if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        let text = if paint::wanted() {
            paint::help(&shown.ansi().to_string())
        } else {
            shown.to_string()
        };
        print!("{text}");
        return 0;
    }
    if paint::wanted_on_stderr() {
        eprint!("{}", shown.ansi());
    } else {
        eprint!("{shown}");
    }
    e.exit_code()
}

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
            eprintln!("{}", paint::error(&e.to_string()));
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
