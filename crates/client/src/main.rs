//! Single Unix client and on-demand daemon.
mod args;
mod base;
mod cli;
mod cloud;
mod codex;
mod comments;
mod daemon;
mod discovery;
mod failures;
mod git_setup;
mod groups;
mod hints;
mod identity;
mod listener;
mod live;
mod mcp;
mod paint;
mod registration;
mod roles;
mod runtime;
mod skills;
mod state;
mod titles;
mod trace;
mod tracking;
mod update;
mod watch;

use live::Line;
use runtime::Home;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::getppid;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// The one session of a worktree, as text, or nothing.
    OnlySession {
        checkout: (PathBuf, substate_protocol::RepositoryId),
    },
    /// The session a command that names none means, as text: the checkout's
    /// or, when another agent works as that one, the agent's own.
    Own {
        checkout: SessionId,
        own: SessionId,
        agent: String,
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
        /// Head a wake with the branch it is for, when one listener waits
        /// for several sessions.
        #[serde(default)]
        labelled: bool,
        /// Add the named keys to the listener the session has, if it has
        /// one, instead of taking over from it.
        #[serde(default)]
        joins: bool,
        #[serde(flatten)]
        said: Box<live::Said>,
    },
    /// Titles were turned off: no session here has one of its tool's, or
    /// says what it is doing.
    ForgetTitles,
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
    /// A newer listener now waits for this session: this wait ends.
    Replaced,
    /// The session this wait listens for was ended.
    Ended,
    /// The listener the session has now watches the named keys too.
    Added,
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
            Reply::Replaced => {
                gone().extend(name.map(Gone::Taken));
                return Ok(());
            }
            Reply::Ended => {
                gone().extend(name.map(Gone::Ended));
                return Ok(());
            }
            Reply::Added => {
                ADDED.store(true, Ordering::Relaxed);
                let name = name.as_deref().unwrap_or_default();
                return writeln!(
                    out,
                    "Added to the listener already running for {name}. It goes on listening: nothing to rearm."
                );
            }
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
    let (root, repository) = git_setup::checkout()?;
    let home = Home::base()?;
    home.outside(&root)?;
    let home = home.for_repository(&repository)?;
    let lock = home.lock_file(substate_client::remote::DAEMON_LOCK)?;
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
        ["watch-file", path, "--session", name, "--json"] => watch::file(path, name),
        _ => Err(io::Error::other(
            "usage: substate watch-file RELPATH [--session NAME] --json",
        )),
    }
}

/// `joins` has a watch that names keys add them to the session's running
/// listener. Only a program that needs the wakes itself takes over. `line`
/// is what a start or watch says of its session, the first if of several.
fn run(args: &[&str], joins: bool, line: Option<Line>) -> io::Result<()> {
    let line = titles::line(line)?;
    // `watch --json` is the same listener. It prints what changed as JSON.
    let json = args.first() == Some(&"watch") && args.contains(&"--json");
    let plain: Vec<&str> = args
        .iter()
        .copied()
        .filter(|arg| *arg != "--json")
        .collect();
    let args = if json { &plain[..] } else { args };
    if !json && codex::intercept(args, line.clone())? {
        return Ok(());
    }
    if args.first() == Some(&"start") {
        cloud::join()?;
    }
    let mut request = match args {
        ["hints", words @ ..] => return hints::run(words),
        ["watch", "--role", name, "--session", session] => {
            return roles::watch(name, session, line);
        }
        ["watch", "--role", name, "--release", "--session", session] => {
            return roles::release(name, session, line);
        }
        ["comment", words @ .., "--session", name] => return comments::comment(words, name),
        ["comments", words @ .., "--session", name] => return comments::list(words, name),
        ["fails", words @ .., "--session", name] => return failures::run(words, name),
        ["discover", options @ ..] => return discovery::run(options),
        ["update"] => return update::run(),
        ["update", "--auto", words @ ..] => return update::choose(words),
        ["skills", words @ ..] => return skills::run(words),
        ["login", words @ ..] => return login(words),
        ["report", files @ ..] => return report(files),
        ["track"] => return tracking::track(),
        ["ignore"] => return tracking::ignore(),
        ["titles", words @ ..] => return titles::run(words),
        ["read", key, "--session", name, "--json"] => return watch::read(key, name),
        [words @ .., "--session", name, "--json"] if words.first() == Some(&"set") => {
            return watch::set(words, name);
        }
        ["watch-file", ..] => return watch_command(args),
        ["mcp"] => return mcp::serve(&identity::default_session()?.0),
        ["mcp", "--session", name] => return mcp::serve(name),
        ["watch", rest @ ..] if several(rest).is_some() => {
            if json {
                return Err(io::Error::other("watch --json takes one session"));
            }
            let (keys, sessions) = several(rest).expect("just matched");
            let action = Action::parse(&[&["watch"], keys].concat())?;
            return watch_sessions(action, line, sessions.iter().skip(1).step_by(2).copied());
        }
        ["start" | "set", ..] | ["watch" | "end"] | ["watch", "--now"] | [.., "--session", _] => {
            session_request(args, json)?
        }
        ["fixture", "advance"] if fixture_mode()? => Request::Advance,
        ["daemon", "status" | "restart"] => Request::Status,
        ["daemon", "stop"] => Request::Stop,
        ["daemon", "diagnostics"] => Request::Diagnostics,
        _ => return Err(io::Error::other(HELP)),
    };
    if let Request::Session {
        joins: asked, said, ..
    } = &mut request
    {
        *asked = joins && !json;
        said.says(line);
    }
    let out = paint::Lines::new(io::stdout().lock(), paint::wanted());
    send_request(args, request, out)
}

/// A session command's request, as the command line sends it.
fn session_request(args: &[&str], json: bool) -> io::Result<Request> {
    let (action, id) = args::session(args)?;
    request_for(id, action, json, false)
}

/// What the command line sends for session `id`, from this directory: in
/// the fixture, for one of its actors. `labelled` names the session in each
/// wake, for one listener of several sessions.
fn request_for(id: SessionId, action: Action, json: bool, labelled: bool) -> io::Result<Request> {
    let fixture = fixture_mode()?;
    if action.starts() && !fixture {
        tracking::check()?;
    }
    if fixture {
        Scenario::login().actor(&id).map_err(io::Error::other)?;
    }
    let named = action.starts() || action.waits() || action == Action::Read;
    let title = if named && !fixture {
        titles::current()?
    } else {
        None
    };
    let acts = (action.starts() || action.waits()) && !fixture;
    let agent = acts.then(identity::agent).flatten();
    Ok(Request::Session {
        guard: None,
        fixture,
        action,
        id,
        dir: std::env::current_dir()?,
        json,
        labelled,
        joins: false,
        said: Box::new(live::Said {
            title,
            surface: agent.as_ref().and_then(|_| identity::surface()),
            remote: agent.as_ref().and_then(|_| identity::remote()),
            agent,
            ..live::Said::default()
        }),
    })
}

/// Send a session command as the command line does, its output to `out`.
fn session_command(args: &[&str], json: bool, out: impl Write) -> io::Result<()> {
    send_request(args, session_request(args, json)?, out)
}

/// The keys and the `--session NAME` pairs of a watch of several sessions.
fn several<'a, 'b>(rest: &'a [&'b str]) -> Option<(&'a [&'b str], &'a [&'b str])> {
    let at = rest.iter().position(|word| *word == "--session")?;
    let (keys, sessions) = rest.split_at(at);
    let paired = sessions
        .chunks(2)
        .all(|p| p[0] == "--session" && p.len() == 2);
    let named = keys.first() == Some(&"--once") || !keys.iter().any(|k| k.starts_with("--"));
    (sessions.len() > 2 && paired && named).then_some((keys, sessions))
}

/// One listener for several sessions, each in its own checkout. The first
/// does `first`, which may name keys, says a line, and the rest only listen. It ends
/// with the first wake for any of them, as a watch of one does. A wake that
/// arrives as it ends is never printed, so it comes again.
fn watch_sessions<'a>(
    first: Action,
    mut says: Option<Line>,
    names: impl Iterator<Item = &'a str>,
) -> io::Result<()> {
    static PRINTING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(vec![]);
    /// Takes the right to print at its first whole wake and keeps it.
    #[derive(Default)]
    struct Held {
        wake: Vec<u8>,
        printed: Option<std::sync::MutexGuard<'static, Vec<String>>>,
    }
    impl Write for Held {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.wake.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.wake.is_empty() {
                return Ok(());
            }
            let printed = self.printed.get_or_insert_with(|| {
                PRINTING
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
            let wake = std::mem::take(&mut self.wake);
            if substate_client::output::news(&String::from_utf8_lossy(&wake), printed) {
                io::stdout().write_all(&wake)?;
            }
            io::stdout().flush()
        }
    }
    let home = std::sync::Arc::new(Home::select(false)?);
    let (done, ended) = std::sync::mpsc::channel();
    let mut waiting = 0;
    let mut first = Some(first);
    for name in names {
        waiting += 1;
        let action = first.take().unwrap_or(Action::Wait);
        let mut request = request_for(SessionId(name.into()), action, false, true)?;
        if let Request::Session { said, .. } = &mut request {
            said.says(says.take());
        }
        let stream = home
            .client(true)?
            .ok_or_else(|| io::Error::other("daemon stopped"))?;
        let (home, done, name) = (home.clone(), done.clone(), name.to_owned());
        std::thread::spawn(move || {
            let out = paint::Lines::new(Held::default(), paint::wanted());
            let _ = done.send((name, communicate(stream, request, Some(&home), out)));
        });
    }
    // A session that ended, or that a newer listener took over, leaves this
    // one waiting for the rest. The others still wait when one wakes; leaving ends them.
    loop {
        let (name, result) = ended.recv().map_err(io::Error::other)?;
        waiting -= 1;
        if waiting == 0 || result.is_err() || !gone().iter().any(|g| g.name() == name) {
            return result;
        }
    }
}

/// A session this listener no longer waits for.
#[derive(Clone)]
enum Gone {
    /// A newer listener waits for it now.
    Taken(String),
    /// It was ended.
    Ended(String),
}

impl Gone {
    fn name(&self) -> &str {
        match self {
            Self::Taken(name) | Self::Ended(name) => name,
        }
    }
}

/// Why this listener no longer waits for `gone`.
fn why(gone: &[Gone]) -> String {
    let names = |ended: bool| {
        let of = gone
            .iter()
            .filter(|g| matches!(g, Gone::Ended(_)) == ended)
            .map(Gone::name);
        of.collect::<Vec<_>>().join(", ")
    };
    let (taken, ended) = (names(false), names(true));
    let mut said = vec![];
    if !taken.is_empty() {
        said.push(format!("A newer listener now waits for {taken}."));
    }
    if !ended.is_empty() {
        said.push(format!("Ended: {ended}."));
    }
    said.join(" ")
}

/// The sessions this listener stopped waiting for while it ran.
fn gone() -> std::sync::MutexGuard<'static, Vec<Gone>> {
    static GONE: std::sync::Mutex<Vec<Gone>> = std::sync::Mutex::new(Vec::new());
    GONE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether this watch only added its keys to a running listener.
static ADDED: AtomicBool = AtomicBool::new(false);

fn send_request(args: &[&str], request: Request, out: impl Write) -> io::Result<()> {
    let bare = args == ["start"];
    let home = Home::select(bare)?;
    // Commands that act as the checkout's own session need it begun; a bare
    // start may begin it.
    let checkout_command = !bare && args::own_session(args);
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
    } else if args == ["daemon", "stop"] {
        home.stop()?
    } else {
        home.client(start && !(checkout_command && home.is_embedded()))?
    };
    match client {
        Some(stream) => {
            let session = match &request {
                Request::Session { id, .. } if bare => Some(id.clone()),
                _ => None,
            };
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
        "Reporting its title, tracked paths, ranges and Git metadata to your configured workspace."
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
    if let Ok((root, _)) = git_setup::checkout()
        && let Some(suggestion) = discovery::suggestion(&root)
    {
        writeln!(out, "{suggestion}")?;
    }
    Ok(())
}

/// What the daemon and the updater run, never a person: kept out of help.
fn internal(args: &[OsString]) -> Option<io::Result<()>> {
    if let [flag, target @ ..] = args
        && flag == update::AUTO
    {
        return Some(update::auto(target.first().and_then(|t| t.to_str())));
    }
    let [only] = args else { return None };
    Some(match only.to_str()? {
        update::SETTLE => update::settle(),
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
    // What a session is doing now is never part of the command to run again.
    let (words, says) = match words.as_slice() {
        [
            "start" | "watch",
            ..,
            flag @ ("--doing" | "--needs-you"),
            text,
        ] => {
            let line = Line {
                text: (*text).to_owned(),
                needs_you: *flag == "--needs-you",
            };
            (words[..words.len() - 2].to_vec(), Some(line))
        }
        _ => (words, None),
    };
    if let ["run", flags @ ..] = words.as_slice() {
        let _job = update::job()?;
        return groups::run(flags, &command);
    }
    if let ["watch", "--follow", rest @ ..] = words.as_slice() {
        return follow(rest, says);
    }
    let silent = says.is_none();
    if let Err(e) = run(&words, true, says) {
        if words.first() == Some(&"watch") && listen_again(&e, &words) {
            return Ok(1);
        }
        return Err(e);
    }
    if words.first() == Some(&"start") {
        update::started();
    }
    if ADDED.load(Ordering::Relaxed) {
        return Ok(0);
    }
    if let Some(line) = moved(&words) {
        eprintln!("{}", paint::warning(&line));
    }
    if silent && rearm(&words).is_none() {
        remind(&words);
    }
    if let Some(line) = rearm(&words) {
        // Agents act on a wake and forget the listener; say it where they look.
        eprintln!("{line}");
        if without_sessions(&words, &gone()).is_some()
            && let Some(ask) = titles::ask()
        {
            eprintln!("{ask}");
        }
    }
    Ok(0)
}

/// After `daemon stop`, say how to listen again with `command`, and
/// whether this was that. Not a rearm line: listening again would start the
/// daemon again.
fn listen_again(error: &io::Error, command: &[&str]) -> bool {
    if !listener::stopped(error) {
        return false;
    }
    let line = format!("{error}. Listen again with: substate {}", command.join(" "));
    eprintln!("{}", paint::error(&line));
    true
}

/// `watch --follow`: one watch after another, each wake printed whole as it
/// comes, for a tool that turns printed lines into messages. It ends only on
/// an error, or once every session it waits for ended or was taken over.
fn follow(rest: &[&str], mut says: Option<Line>) -> io::Result<i32> {
    let mut words = vec!["watch"];
    words.extend(rest);
    let mut told_moved = None;
    loop {
        let began = std::time::Instant::now();
        if let Err(e) = run(&words, false, says.take()) {
            let mut again = vec!["watch", "--follow"];
            again.extend(&words[1..]);
            if listen_again(&e, &again) {
                return Ok(1);
            }
            return Err(e);
        }
        let moved = moved(&words);
        if moved.is_some() && moved != told_moved {
            println!("{}", moved.as_deref().unwrap_or_default());
        }
        told_moved = moved;
        io::stdout().flush()?;
        // Listen on for the sessions neither ended nor taken over, and stop
        // once none is left.
        let left = gone().clone();
        if !left.is_empty() {
            let Some(kept) = without_sessions(&words, &left) else {
                println!("{} This one has stopped.", why(&left));
                return Ok(0);
            };
            words = kept;
            gone().clear();
        }
        // A wait that ends at once, without a wake, is never retried in a spin.
        if began.elapsed() < std::time::Duration::from_secs(1) {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
}

/// `words` without the sessions in `gone`: run with them, a watch would take
/// them back or fail. `None` once all of them are.
fn without_sessions<'a>(words: &[&'a str], gone: &[Gone]) -> Option<Vec<&'a str>> {
    let mut kept = Vec::with_capacity(words.len());
    let mut iter = words.iter();
    while let Some(&word) = iter.next() {
        if word != "--session" {
            kept.push(word);
        } else if let Some(&name) = iter.next()
            && !gone.iter().any(|g| g.name() == name)
        {
            kept.extend(["--session", name]);
        }
    }
    (gone.is_empty() || kept.contains(&"--session")).then_some(kept)
}

/// After a session starts or a watch ends, whether the default branch has
/// moved past this checkout. `watch --now` is for scripts, and says nothing.
fn moved(words: &[&str]) -> Option<String> {
    if !matches!(words.first(), Some(&("start" | "watch"))) || words.contains(&"--now") {
        return None;
    }
    base::moved(&session_name(words)?)
}

/// The session a command names, or the one it acts as.
fn session_name(words: &[&str]) -> Option<String> {
    match words.iter().position(|word| *word == "--session") {
        Some(at) => words.get(at + 1).map(|name| (*name).to_owned()),
        None => Some(identity::default_session().ok()?.0),
    }
}

/// Tell an agent that what it last said it is doing is old, on a command it
/// runs anyway. A watch asks for the next line itself. The command is done:
/// whatever goes wrong here is left unsaid.
fn remind(words: &[&str]) {
    if !words.contains(&"--session") && !args::own_session(words) {
        return;
    }
    let old = || {
        let name = session_name(words)?;
        let line = listener::old_line(&Home::select(false).ok()?, &name).ok()??;
        Some((name, line))
    };
    if let Some((name, line)) = old() {
        eprintln!("{}", paint::warning(&titles::old(&name, &line)));
    }
}

/// A command line clap refused, or its help or version, as clap says it:
/// painted where a terminal reads it.
fn refused(e: &clap::Error) -> i32 {
    use clap::error::ErrorKind;
    let shown = e.render();
    if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
        print!("{}", paint::help(&shown));
        return 0;
    }
    eprint!("{}", paint::clap(&shown, paint::wanted_on_stderr()));
    e.exit_code()
}

/// What a watch that just exited says last: the same command, to run again
/// in the background. `watch --now` and `watch-file` don't listen.
fn rearm(words: &[&str]) -> Option<String> {
    let ["watch", rest @ ..] = words else {
        return None;
    };
    if rest.first() == Some(&"--now") {
        return None;
    }
    if let ["--role", role, "--release", session @ ..] = rest {
        let plain = [&["watch", "--role", role], session].concat().join(" ");
        return Some(format!(
            "To take the role's work again, listen in the background: substate {plain}"
        ));
    }
    // A key's watch ends with its wake, so naming it again is a choice.
    let rest = rest.strip_prefix(&["--once"]).unwrap_or(rest);
    let named = rest.iter().take_while(|w| !w.starts_with("--")).count();
    if named > 0 {
        let plain = [&["watch"], &rest[named..]].concat();
        // Nothing to hear of a key either, for a session that is gone.
        if without_sessions(&plain, &gone()).is_none() {
            return Some(rearm_without(&plain, &gone()));
        }
        let line = rearm_without(&plain, &gone());
        return Some(format!(
            "{line}\nThe wake ended the watch of each key it names. To hear the next change too, name the key again."
        ));
    }
    Some(rearm_without(words, &gone()))
}

/// The rearm line, leaving out sessions in `gone`. With none left, say so.
fn rearm_without(words: &[&str], gone: &[Gone]) -> String {
    match without_sessions(words, gone) {
        Some(kept) => format!(
            "This watch has ended. Act on it, then rearm it in the background: substate {}",
            kept.join(" ")
        ),
        None => format!("{} Don't rearm this one.", why(gone)),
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
    fn a_listening_watch_names_itself_to_rearm() {
        let words = ["watch", "--role", "fixer", "--session", "a"];
        let line = super::rearm(&words).unwrap();
        assert!(line.ends_with("substate watch --role fixer --session a"));
    }

    #[test]
    fn work_handed_back_is_not_handed_back_again() {
        let words = ["watch", "--role", "fixer", "--release", "--session", "a"];
        let line = super::rearm(&words).unwrap();
        assert!(!line.contains("Act on it"), "{line}");
        assert!(line.ends_with("substate watch --role fixer --session a"));
    }

    #[test]
    fn a_read_has_nothing_to_rearm() {
        assert!(super::rearm(&["watch", "--now", "--session", "a"]).is_none());
        assert!(super::rearm(&["watch-file", "src/a.rs", "--json"]).is_none());
    }

    #[test]
    fn a_named_key_is_left_out_of_what_to_rearm() {
        for named in [&["deploy/web", "ci/*"][..], &["--once", "deploy/web"]] {
            let words = [&["watch"], named, &["--session", "a"]].concat();
            let line = super::rearm(&words).unwrap();
            assert!(line.contains("substate watch --session a\n"), "{line}");
            assert!(line.ends_with("name the key again."), "{line}");
        }
    }

    const BOTH: [&str; 5] = ["watch", "--session", "a", "--session", "b"];

    #[test]
    fn a_watch_a_newer_listener_took_over_rearms_only_what_it_kept() {
        use super::Gone::{Ended, Taken};
        for (words, gone, kept) in [
            (&BOTH[..], &[Ended("a".into())][..], " --session b"),
            (&BOTH, &[Taken("a".into())], " --session b"),
            (&["watch"], &[], ""),
        ] {
            let line = super::rearm_without(words, gone);
            let expected = format!("in the background: substate watch{kept}");
            assert!(line.ends_with(&expected), "{line}");
        }
    }

    #[test]
    fn a_watch_with_nothing_left_says_who_waits_now() {
        use super::Gone::{Ended, Taken};
        let taken = || Taken("b".into());
        for (gone, expected) in [
            (
                [Ended("a".into()), taken()],
                "A newer listener now waits for b. Ended: a. Don't rearm this one.",
            ),
            (
                [Taken("a".into()), taken()],
                "A newer listener now waits for a, b. Don't rearm this one.",
            ),
        ] {
            assert_eq!(super::rearm_without(&BOTH, &gone), expected);
        }
    }

    #[test]
    fn a_watch_of_the_checkouts_session_ends_once_that_is_taken() {
        let line = super::rearm_without(&["watch"], &[super::Gone::Taken("a".into())]);
        assert!(line.starts_with("A newer listener"), "{line}");
    }
}
