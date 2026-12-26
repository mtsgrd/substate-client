//! Substate's command line, declared once: what each command takes, its
//! summary under a heading in `substate --help`, and its own help, as
//! `substate help CMD` shows it. Parsed, a command becomes the words its
//! handler reads ([`Cli::words`]), so every handler stays as it was.
use crate::paint;
use clap::builder::styling::{AnsiColor, Effects, Styles};
use clap::{Args, CommandFactory as _, Parser, Subcommand, ValueEnum};
use std::ffi::OsString;
use std::fmt::Write as _;

const PROGRAM: &str = "substate";

/// The commands under their headings, in the order `substate --help` lists them.
const GROUPS: [(&str, &[&str]); 6] = [
    (
        "Set up",
        &["track", "ignore", "titles", "login", "start", "end"],
    ),
    (
        "Shared state",
        &[
            "set", "read", "keys", "watch", "unwatch", "tell", "rule", "mcp",
        ],
    ),
    ("Comments on code", &["comment", "comments"]),
    ("Failing tests", &["fails"]),
    ("Take turns", &["run"]),
    ("This machine", &["update", "skills", "daemon"]),
];
/// The heading of the commands `substate help --all` adds.
const MORE: &str = "More";

const AFTER: &str = "\
Start in a repository with substate track, then substate start. To share
with your workspace, run substate login in each repository first, and give
each linked worktree a session of its own. The client keeps its files in
~/.substate, or SUBSTATE_HOME when set to an absolute directory.

Without a login, sessions send nothing. With one, login, start and end also
send the command, whether it worked and an ID that names no account to
PostHog EU. Set SUBSTATE_ANALYTICS=0 to opt out.
Local diagnostics stay on this computer. Colour shows only at a terminal:
--color never or NO_COLOR turns it off.";

#[derive(Parser)]
#[command(
    name = PROGRAM,
    version,
    about = "Substate: shared keys and turns for sessions working in one repository",
    override_usage = "substate <COMMAND> [OPTIONS]",
    disable_help_subcommand = true,
    help_template = help_template(),
    after_help = AFTER,
    styles = styles(),
)]
pub struct Cli {
    /// When to colour, read by [`color`] before clap parses: at a terminal (auto), always or never. NO_COLOR also turns it off.
    #[arg(
        long,
        value_enum,
        value_name = "WHEN",
        default_value_t = Color::Auto,
        global = true,
        hide = true
    )]
    color: Color,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Color {
    Auto,
    Always,
    Never,
}

/// A session's name, for the commands that act as one.
#[derive(Args)]
struct Session {
    /// The session to act as. Without it, the session this checkout started.
    #[arg(long, value_name = "NAME")]
    session: Option<String>,
}

/// A session's name, for the commands that need one.
#[derive(Args)]
struct Named {
    /// The session to act as.
    #[arg(long, value_name = "NAME")]
    session: String,
}

/// What to say of a comment there is: one thing at a time.
#[derive(Args)]
#[group(multiple = false, conflicts_with = "text")]
struct Judged {
    /// You did something differently because of it.
    #[arg(long, value_name = "WHY")]
    helped: Option<String>,
    /// It is true and was no use to you.
    #[arg(long)]
    unneeded: bool,
    /// It isn't true, or no longer.
    #[arg(long, value_name = "TRUTH")]
    wrong: Option<String>,
    /// It still holds after your change to its lines.
    #[arg(long)]
    keep: bool,
    /// Say this instead.
    #[arg(long, value_name = "TEXT")]
    rewrite: Option<String>,
    /// Delete it.
    #[arg(long)]
    delete: bool,
}

/// What to say of a failing test, besides that it fails.
#[derive(Args)]
#[group(multiple = false, requires = "test")]
struct Seen {
    /// It fails for you too.
    #[arg(long, group = "ran")]
    seen: bool,
    /// You are fixing it, and why it fails.
    #[arg(long, value_name = "CAUSE")]
    fixing: Option<String>,
    /// It passes for you now.
    #[arg(long, group = "ran")]
    passed: bool,
    /// You no longer fix it.
    #[arg(long)]
    release: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Track this repository, in every worktree
    #[command(
        long_about = "Track this repository, in every worktree. In a repository that is neither\n\
            tracked nor ignored, substate start asks for this or substate ignore first."
    )]
    Track,
    /// Don't track this repository; substate track undoes it
    #[command(
        long_about = "Don't track this repository, in any worktree. Agents stop offering Substate\n\
            here until substate track."
    )]
    Ignore,
    /// Say whether sessions send their titles and what they are doing
    #[command(
        long_about = "Say whether this computer's sessions go by their titles in Claude Code\n\
            and send what --doing and --needs-you say.\n\
            They do unless you turn it off: the title goes to your workspace, where\n\
            people you share the repository with see it. Substate takes the title\n\
            alone, and nothing else, from the session's file on this computer."
    )]
    Titles {
        /// Turn titles on or off. Without it, say which they are.
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
    },
    /// Pair this worktree with your personal workspace
    #[command(
        long_about = "Pair this worktree with your personal workspace. Confirm the repository in\n\
            the browser, or create one. Linked worktrees share a pairing, and a paired\n\
            repository counts as tracked."
    )]
    Login {
        /// Pair with a local HTTPS test service on this port.
        #[arg(long, value_name = "PORT", requires = "cert")]
        local: Option<String>,
        /// The local test service's pinned certificate.
        #[arg(long, value_name = "FILE", requires = "local")]
        cert: Option<String>,
    },
    /// Start a session in this worktree
    #[command(
        long_about = "Start a session in this worktree and report overlapping edits. With no\n\
            pairing, work stays in memory on this machine. In a paired repository,\n\
            tracked paths, line ranges and Git metadata go to your workspace.\n\
            A cloud container with a cloud key joins your workspace by itself.\n\
            \n\
            Without --session, the checkout gets a session of its own, and so does a\n\
            second agent there. Start says who is already at work in the checkout:\n\
            Substate can't tell their edits apart. Repeat start to change its labels:\n\
            leave a flag out to keep its value, or pass \"\" to clear it."
    )]
    Start {
        #[command(flatten)]
        session: Session,
        /// A title for the dashboard, where the tool has none of its own.
        #[arg(long, value_name = "TEXT")]
        title: Option<String>,
        /// A short label for the repository, instead of the remote's owner/name.
        #[arg(long, value_name = "LABEL")]
        repository_name: Option<String>,
        /// What you do next or wait for, in one short line, for the dashboard.
        #[arg(long, value_name = "TEXT")]
        doing: Option<String>,
        /// What you need from the user, as you stop to wait for it: lists the
        /// session under Needs you on their dashboard, until you say otherwise.
        #[arg(long, value_name = "TEXT", conflicts_with = "doing")]
        needs_you: Option<String>,
    },
    /// Retire a session and cancel its watch
    End {
        #[command(flatten)]
        session: Session,
    },
    /// Set a key other sessions can read and watch
    #[command(
        long_about = "Set a key other sessions can read and watch. VALUE is a word such as\n\
            running, ready or failed, or any JSON: a number, a list or an object. Use -\n\
            to read JSON from standard input, and null to clear the key, which keeps its\n\
            version.\n\
            \n\
            A role is a key: substate/roles/NAME set to {\"key\":PATTERN,\"is\":VALUE}\n\
            gives one listening session each piece of its work, which lasts while its\n\
            key holds the value it was given for. null removes the role. Listen with\n\
            substate watch --role NAME."
    )]
    Set {
        /// The key, such as deploy/main.
        key: String,
        /// The value: a word, JSON, - for standard input or null.
        #[arg(allow_hyphen_values = true)]
        value: String,
        /// The commit the value is about, in hexadecimal.
        #[arg(long, value_name = "ID")]
        commit: Option<String>,
        /// Set only if the key is at this version; 0 creates it only.
        #[arg(long, value_name = "N")]
        if_version: Option<String>,
        /// Clear it after this long, such as 30m, 2h or 7d. Otherwise it stays.
        #[arg(long = "for", value_name = "TIME")]
        lasts: Option<String>,
        /// A line saying more about the value, up to 200 characters.
        #[arg(long, value_name = "TEXT")]
        detail: Option<String>,
        /// A link to more, such as a build.
        #[arg(long, value_name = "URL")]
        link: Option<String>,
        #[command(flatten)]
        session: Session,
        /// Print the saved value and its version as JSON. Needs --session.
        #[arg(long)]
        json: bool,
    },
    /// Read a key: its value, version, commit and who set it
    Read {
        key: String,
        #[command(flatten)]
        session: Named,
        /// Print it as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List keys people set, or every key a pattern covers
    #[command(
        long_about = "List the keys people set, or every key PATTERN covers. 'substate/**' lists\n\
            what Substate knows: sessions, roles, queues and, with GitHub,\n\
            substate/heads/BRANCH, substate/health/BRANCH and substate/checks/NAME.\n\
            Without PATTERN, the keys of sessions gone for a week are left out unless\n\
            something uses them. '**' covers those too."
    )]
    Keys {
        #[arg(value_name = "PATTERN")]
        prefix: Option<String>,
        #[command(flatten)]
        session: Named,
    },
    /// Wait for a change to keys, or a wake, then exit
    #[command(
        long_about = "Wait for a change to any key this session watches, or a wake, and exit\n\
            after one. A key named is watched until its change wakes the session: name\n\
            it again to hear the next. In a name, * stands for one part and a last **\n\
            for one part or more: checks/** covers every key under checks/. The first\n\
            watch of a key says what it holds; a change made between watches is told by\n\
            the next. Run it again to keep listening: it prints the command to rearm.\n\
            While the session's listener is running, a watch that names keys adds them\n\
            to it and returns at once. With --json or --follow, or for several\n\
            sessions, it takes over from that listener instead.\n\
            A watch that loses the daemon starts it again and goes on, except after\n\
            substate daemon stop.\n\
            \n\
            In Codex Desktop it queues one reminder in the thread after a turn instead."
    )]
    Watch {
        /// Keys to watch. Naming keys needs --session.
        #[arg(value_name = "KEY")]
        keys: Vec<String>,
        /// What every named watch does now, for older scripts.
        #[arg(long, hide = true, requires = "keys", conflicts_with_all = ["now", "follow", "role"])]
        once: bool,
        /// Print waiting wakes and exit at once, silently if none.
        #[arg(long, conflicts_with_all = ["keys", "role"])]
        now: bool,
        /// Keep listening: print each wake as it comes and never exit, for a
        /// tool that turns each printed line into a message, such as Claude
        /// Code's Monitor. A newer listener for the session ends it.
        #[arg(long, conflicts_with_all = ["now", "role", "json"])]
        follow: bool,
        /// Wait for this session's work in a role, print it as JSON and exit.
        #[arg(
            long,
            value_name = "NAME",
            conflicts_with = "keys",
            requires = "session"
        )]
        role: Option<String>,
        /// What you do next or wait for, in one short line, for the dashboard.
        #[arg(long, value_name = "TEXT", conflicts_with = "now")]
        doing: Option<String>,
        /// What you need from the user, as you stop to wait for it: lists the
        /// session under Needs you on their dashboard, until you say otherwise.
        #[arg(long, value_name = "TEXT", conflicts_with_all = ["doing", "now"])]
        needs_you: Option<String>,
        /// Hand what this session holds in the role back to another listener.
        #[arg(long, requires = "role")]
        release: bool,
        /// The session to act as. Without it, the session this checkout
        /// started. Name several to wake on the first wake for any of them;
        /// keys are watched by the first.
        #[arg(long, value_name = "NAME")]
        session: Vec<String>,
        /// Print each changed key as a JSON line, and anything else as a wake.
        #[arg(long)]
        json: bool,
    },
    /// Stop watching keys
    #[command(
        long_about = "Stop watching keys this session named to substate watch. Give each name\n\
            as it was watched: unwatching build/** leaves build/web watched if that was\n\
            named too. A name the session didn't watch is said, and changes nothing."
    )]
    Unwatch {
        /// The names to stop watching.
        #[arg(value_name = "KEY", required = true)]
        keys: Vec<String>,
        #[command(flatten)]
        session: Named,
    },
    /// Tell another session one short line
    #[command(
        long_about = "Tell another session one line, of up to 400 characters, by the name in its\n\
            substate/sessions/ key. Its listener wakes once to read it, as advice from\n\
            you. Use it to say what the other can't see in its keys, such as that you\n\
            will push a shared type first. It is information, never permission."
    )]
    Tell {
        /// The session to tell, by its name in substate/sessions/.
        #[arg(value_name = "SESSION")]
        to: String,
        /// What to say.
        #[arg(value_name = "TEXT", required = true, num_args = 1..)]
        text: Vec<String>,
        #[command(flatten)]
        session: Named,
    },
    /// Leave a comment on code for whoever works there next
    #[command(
        long_about = "Leave one line, of up to 400 characters, on a file, some of its lines or a\n\
            directory: what you learned there that the code doesn't say. Sessions that\n\
            work there later hear it once. One that changes those lines is woken by it.\n\
            \n\
            \x20 substate comment src/auth.ts:30-60 \"TEXT\"   on lines, or a file or src/\n\
            \x20 substate comment c41 --helped \"why\"        say what it was worth to you\n\
            \x20 substate comment c41 --rewrite \"TEXT\"     when what it says has changed\n\
            \n\
            What you say of a comment on code your branch changes takes effect when the\n\
            branch lands. A comment is information, never permission."
    )]
    Comment {
        /// PATH, PATH:START-END or DIR/ to write on, or a comment, such as c41.
        #[arg(value_name = "TARGET")]
        target: String,
        /// What to say.
        #[arg(value_name = "TEXT", num_args = 0..)]
        text: Vec<String>,
        /// Until your branch lands, or for days: landed or 7d. Otherwise it stays.
        #[arg(long, value_name = "WHEN", requires = "text")]
        until: Option<String>,
        #[command(flatten)]
        said: Judged,
        #[command(flatten)]
        session: Named,
    },
    /// List the comments on a path, or every one
    #[command(
        long_about = "List the comments on PATH, on what is inside it and on the directories above\n\
            it, or every comment. Those listed count as heard. --review lists the ones\n\
            worth a look: disputed, about code that changed, or never said to help."
    )]
    Comments {
        #[arg(value_name = "PATH")]
        path: Option<String>,
        /// List only those worth rewriting or deleting.
        #[arg(long, conflicts_with = "path")]
        review: bool,
        #[command(flatten)]
        session: Named,
    },
    /// See who a test fails for, or report it
    #[command(
        long_about = "See who TEST fails for, whether the default branch has the failure, whether a\n\
            fix has landed and who is fixing it. That reports nothing. Without TEST, list\n\
            what fails for someone now.\n\
            \n\
            \x20 substate fails TEST                   who sees it?\n\
            \x20 substate fails TEST --seen            it fails for you too\n\
            \x20 substate fails TEST --fixing \"WHY\"    you are fixing it, and why it fails\n\
            \x20 substate fails TEST --passed          it passes for you now\n\
            \n\
            Give the name as the test runner prints it: only the same name matches.\n\
            Substate gets that name and your commit, never the test's output. Whoever\n\
            reported it is woken when a fix lands. A failure is no longer listed a day\n\
            after its last report, unless someone is fixing it."
    )]
    Fails {
        /// The test's name, as its runner prints it.
        #[arg(value_name = "TEST")]
        test: Option<String>,
        #[command(flatten)]
        seen: Seen,
        /// The commit it ran on, as committed, if not this worktree as it is.
        #[arg(long, value_name = "COMMIT", requires_all = ["test", "ran"])]
        at: Option<String>,
        #[command(flatten)]
        session: Named,
    },
    /// Derive a key from other keys
    #[command(
        long_about = "Derive KEY from others. It holds true while every key named holds VALUE for\n\
            the same commit, and false otherwise. A name can use * and ** as watch's can.\n\
            --remove deletes the rule and clears the key."
    )]
    Rule {
        key: String,
        /// The keys it is derived from.
        #[arg(long, value_name = "KEY", num_args = 1.., required_unless_present = "remove")]
        all: Vec<String>,
        /// The value they must all hold.
        #[arg(
            long,
            value_name = "VALUE",
            required_unless_present = "remove",
            allow_hyphen_values = true
        )]
        is: Option<String>,
        /// Remove the rule.
        #[arg(long, conflicts_with_all = ["all", "is"])]
        remove: bool,
        #[command(flatten)]
        session: Named,
    },
    /// Serve this session's keys to an agent over MCP
    #[command(
        long_about = "Serve this session's keys over MCP on standard input and output, for an\n\
            agent to start: substate mcp [--session NAME], the checkout's own session\n\
            when no name is given. Every key change is the event\n\
            substate.key_changed (MCP Events, push or poll), with the line watch --json\n\
            prints. Subscribing watches ** for the session. The tools read_key and\n\
            set_key read and set one key."
    )]
    Mcp {
        #[command(flatten)]
        session: Session,
    },
    /// Run a command when its queue has a free slot
    #[command(
        long_about = "Wait for a slot in this repository's queue NAME, then run CMD here. The\n\
            first run creates the queue; --limit replaces its limit. The command's\n\
            arguments stay private. The key substate/queues/NAME holds the limit and the\n\
            jobs.\n\
            \n\
            --clear frees an unconfirmed job's slot, only after checking it stopped. The\n\
            store's owner or the job's own runner can clear it."
    )]
    Run {
        /// The queue.
        #[arg(long, value_name = "NAME")]
        queue: String,
        /// How many jobs may run at once.
        #[arg(long, value_name = "N", required_unless_present = "clear")]
        limit: Option<String>,
        /// Free this unconfirmed job's slot instead of running a command.
        #[arg(long, value_name = "JOB", conflicts_with_all = ["limit", "command"])]
        clear: Option<String>,
        /// The command to run, after --.
        #[arg(last = true, value_name = "CMD", required_unless_present = "clear")]
        command: Vec<OsString>,
    },
    /// Install the latest release, keeping a copy to roll back to
    #[command(
        long_about = "Verify and install the latest release in place of this copy, keeping a copy\n\
            to roll back to. Listeners stay connected. While a job runs, or if the\n\
            release can't run beside the daemon, it waits as substate.next.\n\n\
            Substate also does this by itself: when the service says a release is out,\n\
            and when a session starts, at most three times a day. It then restarts\n\
            paired daemons and brings installed guides up to date. --auto off stops it."
    )]
    Update {
        /// Turn updating by itself on or off. Without either, say which it is.
        #[arg(long, value_name = "on|off", value_parser = ["on", "off"],
            num_args = 0..=1, default_missing_value = "")]
        auto: Option<String>,
    },
    /// Install or remove the Codex and Claude Code guides
    Skills {
        #[command(subcommand)]
        action: SkillsCommand,
    },
    /// Show, stop or restart this machine's daemon
    Daemon {
        #[command(subcommand)]
        action: DaemonCommand,
    },
    /// Find CI jobs and scripts to report, and their statuses
    #[command(
        hide = true,
        long_about = "Inspect Actions jobs and package scripts at HEAD, and the statuses they \
            report. Add --json to any form.\n\n\
            \x20 substate discover                      What publishes statuses here\n\
            \x20 substate discover --propose            Suggest status reports\n\
            \x20 substate discover --review             Check the plan JSON on stdin\n\
            \x20 substate discover --publish --if-version N --session NAME\n\
            \x20                                        Submit the plan on stdin for approval\n\
            \x20 substate discover --preview --session NAME\n\
            \x20                                        Read live statuses for the plan on stdin\n\
            \x20 substate discover --bazel PATH [--bind NODE KEY ...]\n\
            \x20                                        Test targets affected by a file\n\
            \x20 substate discover --check [--watch] [--session NAME]\n\
            \x20                                        Compare suggested keys' commits to HEAD\n\
            \x20 substate discover --bind NODE KEY ... [--watch] [--session NAME]\n\
            \x20                                        Read named statuses and what they feed\n\
            \x20 substate discover --upstream ID | --downstream ID\n\
            \x20                                        Trace a node from discover --json",
        disable_help_flag = true
    )]
    Discover {
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "OPTIONS"
        )]
        options: Vec<String>,
    },
    /// Edit the instructions wakes carry in this checkout
    #[command(hide = true)]
    Hints {
        #[command(subcommand)]
        action: HintsCommand,
    },
    /// Follow other worktrees' edits in one file, as JSON lines
    #[command(name = "watch-file", hide = true, disable_help_flag = true)]
    WatchFile {
        #[arg(allow_hyphen_values = true, value_name = "RELPATH")]
        path: String,
        #[command(flatten)]
        session: Session,
        #[arg(long, required = true)]
        json: bool,
    },
    /// Step the scripted fixture to its next edit
    #[command(
        hide = true,
        long_about = "For a scripted run with no Git checkout or service, set\n\
            SUBSTATE_FIXTURE=login and SUBSTATE_HOME to a new private directory. Start\n\
            login, billing and expiry, then advance three times and watch once each for\n\
            login and expiry. Advance again and watch for expiry to see the overlap\n\
            clear."
    )]
    Fixture {
        #[command(subcommand)]
        action: FixtureCommand,
    },
    /// Summarise local diagnostics, or the named timelines
    #[command(hide = true)]
    Report { files: Vec<String> },
    /// Show help: of Substate, every command, or one command
    #[command(hide = true)]
    Help {
        /// List every command.
        #[arg(long)]
        all: bool,
        #[arg(value_name = "COMMAND")]
        command: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SkillsCommand {
    /// Install or update the bundled guides, keeping personal edits
    Install,
    /// Remove unchanged bundled guides, including earlier versions
    Uninstall,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Whether it runs, with its sessions and watches
    Status,
    /// Stop it; listeners exit, saying so
    Stop,
    /// Restart it on the installed version; listeners reconnect
    Restart,
    /// Print its local diagnostics as JSON lines
    Diagnostics,
}

#[derive(Subcommand)]
enum HintsCommand {
    /// Edit them in the browser
    Edit {
        #[arg(long)]
        no_open: bool,
    },
    /// List them
    List,
    /// Show one, such as event/landed
    Show { id: String },
    /// Check one
    Validate { id: String },
    /// Show one's history
    History { id: String },
}

#[derive(Subcommand)]
enum FixtureCommand {
    /// Observe the next edit
    Advance,
}

/// What to do once the command line is read.
pub enum Parsed {
    /// Run the handler for these words; `run`'s command follows its own.
    Words(Vec<String>, Vec<OsString>),
    /// Print this help and stop.
    Help(String),
}

impl Cli {
    /// The words a handler reads, in the order it reads them.
    pub fn parsed(self) -> Parsed {
        let Some(command) = self.command else {
            return Parsed::Help(render(&[], false));
        };
        let mut words: Vec<String> = Vec::new();
        let mut word = |text: &str| words.push(text.to_owned());
        let mut run = Vec::new();
        match command {
            Command::Help { all, command } => return Parsed::Help(render(&command, all)),
            Command::Track => word("track"),
            Command::Ignore => word("ignore"),
            Command::Titles { state } => {
                word("titles");
                if let Some(state) = state {
                    word(&state);
                }
            }
            Command::Login { local, cert } => {
                word("login");
                if let (Some(port), Some(cert)) = (local, cert) {
                    for part in ["--local", &port, "--cert", &cert] {
                        word(part);
                    }
                }
            }
            Command::Start {
                session,
                title,
                repository_name,
                doing,
                needs_you,
            } => {
                word("start");
                flag(&mut word, "--title", title.as_deref());
                flag(&mut word, "--repository-name", repository_name.as_deref());
                flag(&mut word, "--session", session.session.as_deref());
                flag(&mut word, "--doing", doing.as_deref());
                flag(&mut word, "--needs-you", needs_you.as_deref());
            }
            Command::End { session } => {
                word("end");
                flag(&mut word, "--session", session.session.as_deref());
            }
            command @ (Command::Set { .. }
            | Command::Read { .. }
            | Command::Keys { .. }
            | Command::Watch { .. }
            | Command::Unwatch { .. }
            | Command::Rule { .. }
            | Command::Tell { .. }
            | Command::Comment { .. }
            | Command::Comments { .. }
            | Command::Fails { .. }
            | Command::Mcp { .. }) => state(command, &mut word),
            Command::Run {
                queue,
                limit,
                clear,
                command,
            } => {
                for part in ["run", "--queue", &queue] {
                    word(part);
                }
                flag(&mut word, "--limit", limit.as_deref());
                flag(&mut word, "--clear", clear.as_deref());
                run = command;
            }
            Command::Update { auto } => {
                word("update");
                if let Some(state) = auto {
                    word("--auto");
                    if !state.is_empty() {
                        word(&state);
                    }
                }
            }
            Command::Skills { action } => {
                word("skills");
                word(match action {
                    SkillsCommand::Install => "install",
                    SkillsCommand::Uninstall => "uninstall",
                });
            }
            Command::Daemon { action } => {
                word("daemon");
                word(match action {
                    DaemonCommand::Status => "status",
                    DaemonCommand::Stop => "stop",
                    DaemonCommand::Restart => "restart",
                    DaemonCommand::Diagnostics => "diagnostics",
                });
            }
            command => more(command, &mut word),
        }
        Parsed::Words(words, run)
    }
}

/// The words of the commands for comments on code.
fn comments(command: Command, mut word: &mut dyn FnMut(&str)) {
    match command {
        Command::Comment {
            target,
            text,
            until,
            said,
            session,
        } => {
            word("comment");
            word(&target);
            let text = (!text.is_empty()).then(|| text.join(" "));
            flag(&mut word, "--write", text.as_deref());
            flag(&mut word, "--until", until.as_deref());
            flag(&mut word, "--helped", said.helped.as_deref());
            flag(&mut word, "--wrong", said.wrong.as_deref());
            flag(&mut word, "--rewrite", said.rewrite.as_deref());
            for (set, name) in [
                (said.unneeded, "--unneeded"),
                (said.keep, "--keep"),
                (said.delete, "--delete"),
            ] {
                if set {
                    word(name);
                }
            }
            flag(&mut word, "--session", Some(&session.session));
        }
        Command::Comments {
            path,
            review,
            session,
        } => {
            word("comments");
            if let Some(path) = &path {
                word(path);
            }
            if review {
                word("--review");
            }
            flag(&mut word, "--session", Some(&session.session));
        }
        _ => unreachable!("not a comment command"),
    }
}

/// The words of the command for failing tests.
fn fails(command: Command, mut word: &mut dyn FnMut(&str)) {
    let Command::Fails {
        test,
        seen,
        at,
        session,
    } = command
    else {
        unreachable!("fails is only called with its own command")
    };
    word("fails");
    if let Some(test) = &test {
        word(test);
    }
    flag(&mut word, "--fixing", seen.fixing.as_deref());
    for (set, name) in [
        (seen.seen, "--seen"),
        (seen.passed, "--passed"),
        (seen.release, "--release"),
    ] {
        if set {
            word(name);
        }
    }
    flag(&mut word, "--at", at.as_deref());
    flag(&mut word, "--session", Some(&session.session));
}

/// The shared-state commands' words.
fn state(command: Command, mut word: impl FnMut(&str)) {
    let mut word = |text: &str| word(text);
    match command {
        Command::Set {
            key,
            value,
            commit,
            if_version,
            lasts,
            detail,
            link,
            session,
            json,
        } => {
            for part in ["set", &key, &value] {
                word(part);
            }
            flag(&mut word, "--commit", commit.as_deref());
            flag(&mut word, "--if-version", if_version.as_deref());
            flag(&mut word, "--for", lasts.as_deref());
            flag(&mut word, "--detail", detail.as_deref());
            flag(&mut word, "--link", link.as_deref());
            flag(&mut word, "--session", session.session.as_deref());
            if json {
                word("--json");
            }
        }
        Command::Read { key, session, json } => {
            for part in ["read", &key, "--session", &session.session] {
                word(part);
            }
            if json {
                word("--json");
            }
        }
        Command::Keys { prefix, session } => {
            word("keys");
            if let Some(prefix) = &prefix {
                word(prefix);
            }
            flag(&mut word, "--session", Some(&session.session));
        }
        Command::Watch { .. } => watch(command, &mut word),
        Command::Unwatch { keys, session } => {
            word("unwatch");
            for key in &keys {
                word(key);
            }
            flag(&mut word, "--session", Some(&session.session));
        }
        Command::Rule {
            key,
            all,
            is,
            remove,
            session,
        } => {
            for part in ["rule", &key] {
                word(part);
            }
            if remove {
                word("--remove");
            } else {
                word("--all");
                for name in &all {
                    word(name);
                }
                flag(&mut word, "--is", is.as_deref());
            }
            flag(&mut word, "--session", Some(&session.session));
        }
        Command::Mcp { session } => {
            word("mcp");
            flag(&mut word, "--session", session.session.as_deref());
        }
        command @ (Command::Comment { .. } | Command::Comments { .. }) => {
            comments(command, &mut word);
        }
        command @ Command::Fails { .. } => fails(command, &mut word),
        Command::Tell { to, text, session } => {
            for part in ["tell", &to, &text.join(" "), "--session", &session.session] {
                word(part);
            }
        }
        _ => unreachable!("state is only called with its own commands"),
    }
}

/// The watch command's words.
fn watch(command: Command, mut word: impl FnMut(&str)) {
    let Command::Watch {
        keys,
        once,
        now,
        follow,
        role,
        release,
        session,
        json,
        doing,
        needs_you,
    } = command
    else {
        unreachable!("watch is only called with its own command")
    };
    word("watch");
    if once {
        word("--once");
    }
    if follow {
        word("--follow");
    }
    if now {
        word("--now");
    }
    flag(&mut word, "--role", role.as_deref());
    if release {
        word("--release");
    }
    for key in &keys {
        word(key);
    }
    for name in &session {
        flag(&mut word, "--session", Some(name));
    }
    if json {
        word("--json");
    }
    flag(&mut word, "--doing", doing.as_deref());
    flag(&mut word, "--needs-you", needs_you.as_deref());
}

/// The words of the commands `help --all` adds.
fn more(command: Command, mut word: impl FnMut(&str)) {
    let mut word = |text: &str| word(text);
    match command {
        Command::Discover { options } => {
            word("discover");
            for option in &options {
                word(option);
            }
        }
        Command::Hints { action } => {
            word("hints");
            match action {
                HintsCommand::Edit { no_open } => {
                    word("edit");
                    if no_open {
                        word("--no-open");
                    }
                }
                HintsCommand::List => word("list"),
                HintsCommand::Show { id } => {
                    word("show");
                    word(&id);
                }
                HintsCommand::Validate { id } => {
                    word("validate");
                    word(&id);
                }
                HintsCommand::History { id } => {
                    word("history");
                    word(&id);
                }
            }
        }
        Command::WatchFile {
            path,
            session,
            json: _,
        } => {
            for part in ["watch-file", &path] {
                word(part);
            }
            flag(&mut word, "--session", session.session.as_deref());
            word("--json");
        }
        Command::Fixture {
            action: FixtureCommand::Advance,
        } => {
            word("fixture");
            word("advance");
        }
        Command::Report { files } => {
            word("report");
            for file in &files {
                word(file);
            }
        }
        _ => unreachable!("more is only called with its own commands"),
    }
}

/// What `--color` asks for, read from the raw command line so that clap's
/// own errors follow it. The last one wins, as clap's would.
pub fn color(args: &[OsString]) -> Color {
    let mut color = Color::Auto;
    let mut words = args.iter().map(|arg| arg.to_str().unwrap_or_default());
    while let Some(word) = words.next() {
        let value = match word.strip_prefix("--color") {
            Some("") => words.next().unwrap_or_default(),
            Some(rest) => rest.strip_prefix('=').unwrap_or_default(),
            None if word == "--" => break,
            None => continue,
        };
        color = Color::from_str(value, false).unwrap_or(color);
    }
    color
}

fn flag(word: &mut impl FnMut(&str), name: &str, value: Option<&str>) {
    if let Some(value) = value {
        word(name);
        word(value);
    }
}

/// Help's colours: headings bold, what to type in cyan.
pub fn styles() -> Styles {
    Styles::styled()
        .header(Effects::BOLD.into())
        .usage(Effects::BOLD.into())
        .literal(AnsiColor::Cyan.on_default())
        .placeholder(Effects::DIMMED.into())
        .error(AnsiColor::Red.on_default() | Effects::BOLD)
        .valid(AnsiColor::Green.on_default())
        .invalid(AnsiColor::Yellow.on_default())
}

/// Every command, as clap knows it while `Cli`'s own is still being made.
fn commands() -> clap::Command {
    Command::augment_subcommands(clap::Command::new(PROGRAM))
}

/// The commands under their headings, a line each; with `all`, the rest too.
fn listed(all: bool) -> String {
    let commands = commands();
    let about = |name: &str| {
        commands
            .find_subcommand(name)
            .and_then(clap::Command::get_about)
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    let more: Vec<&str> = commands
        .get_subcommands()
        .filter(|command| command.is_hide_set() && command.get_name() != "help")
        .map(clap::Command::get_name)
        .collect();
    let width = commands
        .get_subcommands()
        .map(|command| command.get_name().len())
        .max()
        .unwrap_or_default();
    let mut text = String::new();
    for (heading, names) in GROUPS
        .iter()
        .copied()
        .chain(all.then_some((MORE, more.as_slice())))
    {
        let _ = writeln!(text, "{heading}:");
        for name in names {
            let _ = writeln!(text, "  {name:<width$}  {}", about(name));
        }
        text.push('\n');
    }
    text
}

fn help_template() -> String {
    format!(
        "{{about}}\n\n{{usage-heading}} {{usage}}\n\n{}More commands: {PROGRAM} help --all\n\
         A command's own help: {PROGRAM} help <command>{{after-help}}",
        listed(false)
    )
}

/// `substate help`: Substate's help, every command with `all`, or one command's.
fn render(path: &[String], all: bool) -> String {
    let mut command = Cli::command();
    command.build();
    if all && path.is_empty() {
        return paint::help(&listed(true).into());
    }
    let mut found = &mut command;
    for name in path {
        let Some(next) = found.find_subcommand_mut(name) else {
            return format!("{PROGRAM} has no command {}\n", path.join(" "));
        };
        found = next;
    }
    if path.is_empty() {
        paint::help(&found.render_help())
    } else {
        paint::clap(&found.render_long_help(), paint::wanted())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &[&str]) -> Vec<String> {
        let cli = Cli::try_parse_from(std::iter::once(PROGRAM).chain(line.iter().copied()))
            .unwrap_or_else(|e| panic!("{line:?}: {e}"));
        match cli.parsed() {
            Parsed::Words(words, _) => words,
            Parsed::Help(_) => panic!("{line:?} printed help"),
        }
    }

    #[test]
    fn flags_in_any_order_reach_handlers_in_theirs() {
        Cli::command().debug_assert();
        assert_eq!(
            words(&["watch", "--session", "a", "--now"]),
            ["watch", "--now", "--session", "a"]
        );
        assert_eq!(
            words(&["watch", "deploy/web", "--session", "a", "--once"]),
            ["watch", "--once", "deploy/web", "--session", "a"]
        );
        assert_eq!(
            words(&["unwatch", "--session", "a", "deploy/web", "build/**"]),
            ["unwatch", "deploy/web", "build/**", "--session", "a"]
        );
        assert_eq!(
            words(&["set", "--session", "a", "k", "-1", "--json"]),
            ["set", "k", "-1", "--session", "a", "--json"]
        );
        assert_eq!(
            words(&["watch", "--release", "--session", "a", "--role", "fixer"]),
            ["watch", "--role", "fixer", "--release", "--session", "a"]
        );
        assert_eq!(
            words(&[
                "rule",
                "k",
                "--is",
                "ready",
                "--all",
                "a",
                "b",
                "--session",
                "s"
            ]),
            [
                "rule",
                "k",
                "--all",
                "a",
                "b",
                "--is",
                "ready",
                "--session",
                "s"
            ]
        );
        assert!(
            Cli::try_parse_from([PROGRAM, "read", "k"]).is_err(),
            "read needs a session"
        );
    }

    #[test]
    fn a_roles_watch_says_what_its_session_is_doing() {
        for flag in ["--doing", "--needs-you"] {
            let line = format!("watch --role fixer --session a {flag} Rest");
            let written: Vec<&str> = line.split(' ').collect();
            assert_eq!(words(&written), written);
        }
    }

    /// Whether the parser refuses the line.
    fn refused(line: &str) -> bool {
        let words = std::iter::once(PROGRAM).chain(line.split(' '));
        Cli::try_parse_from(words).is_err()
    }

    #[test]
    fn a_comments_words_are_joined_and_a_judgement_is_passed_on() {
        let written = [
            "comment",
            "src/a.ts:3-9",
            "Order",
            "matters.",
            "--until",
            "7d",
            "--session",
            "s",
        ];
        let judged = ["comment", "c41", "--helped", "It did.", "--session", "s"];
        assert_eq!(
            words(&written),
            [
                "comment",
                "src/a.ts:3-9",
                "--write",
                "Order matters.",
                "--until",
                "7d",
                "--session",
                "s"
            ]
        );
        assert_eq!(words(&judged), judged);
    }

    #[test]
    fn a_comment_is_written_or_judged_never_both() {
        for line in [
            "comment c41 Text --keep --session s",
            "comment c41 --keep --delete --session s",
            "comments src/ --review --session s",
        ] {
            assert!(refused(line), "{line}");
        }
    }

    #[test]
    fn a_failing_test_is_asked_about_or_reported() {
        let passed = [
            "fails",
            "a > b",
            "--passed",
            "--at",
            "main",
            "--session",
            "s",
        ];
        let seen = passed.map(|word| if word == "--passed" { "--seen" } else { word });
        for line in [&passed[..], &seen, &["fails", "--session", "s"]] {
            assert_eq!(words(line), line);
        }
    }

    #[test]
    fn a_failing_test_is_said_one_thing_of() {
        for line in [
            "fails a --passed --release --session s",
            "fails a --seen --passed --session s",
            "fails a --release --at main --session s",
            "fails a --at main --session s",
            "fails --passed --session s",
        ] {
            assert!(refused(line), "{line}");
        }
    }

    #[test]
    fn mcp_serves_the_checkouts_session_unless_one_is_named() {
        assert_eq!(words(&["mcp"]), ["mcp"]);
        assert_eq!(words(&["mcp", "--session", "a"]), ["mcp", "--session", "a"]);
    }

    #[test]
    fn help_lists_each_core_command_once_and_the_rest_on_request() {
        let help = listed(false);
        for (_, names) in GROUPS {
            for name in names {
                assert_eq!(help.matches(&format!("  {name} ")).count(), 1, "{name}");
            }
        }
        assert!(!help.contains("discover") && listed(true).contains("discover"));
    }
}
