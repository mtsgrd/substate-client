//! Whether the user wants Substate in this repository. An agent asks once;
//! the answer stays in the Substate home, shared by every worktree of the
//! repository, until the user changes it.
use crate::runtime::Home;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::PathBuf;
use substate_protocol::RepositoryId;

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Tracked,
    Ignored,
    Undecided,
}

const TRACKED: &str = "tracked";
const IGNORED: &str = "ignored";

pub const UNDECIDED: &str = "Substate doesn't track this repository yet. Ask the user whether to \
track it. If yes, run substate track and start again. If no, run substate ignore and don't \
mention Substate here unless the user does.";
pub const IGNORING: &str =
    "The user chose not to track this repository. Run substate track only if they ask for it.";

fn path(home: &Home, repository: &RepositoryId) -> PathBuf {
    home.path()
        .join(substate_client::remote::TRACKING)
        .join(&repository.0)
}

pub fn decision(home: &Home, repository: &RepositoryId) -> io::Result<Decision> {
    match fs::read_to_string(path(home, repository)) {
        Ok(text) if text.trim_end() == TRACKED => Ok(Decision::Tracked),
        Ok(text) if text.trim_end() == IGNORED => Ok(Decision::Ignored),
        Ok(_) => Err(io::Error::other("unreadable tracking decision")),
        // A repository set up before Substate asked was chosen then.
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(if home.set_up(repository)? {
            Decision::Tracked
        } else {
            Decision::Undecided
        }),
        Err(e) => Err(e),
    }
}

fn record(home: &Home, repository: &RepositoryId, word: &str) -> io::Result<()> {
    let file = path(home, repository);
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(file, format!("{word}\n"))
}

fn current() -> io::Result<(Home, RepositoryId)> {
    let (_, repository) = substate_observation::discover(std::env::current_dir()?)
        .map_err(|_| io::Error::other("run this inside a Git repository"))?;
    Ok((Home::base()?, repository))
}

/// `substate track`: the user wants Substate in this repository.
pub fn track() -> io::Result<()> {
    let (home, repository) = current()?;
    record(&home, &repository, TRACKED)?;
    // Without a login, sessions are local and start names them itself: a
    // named start would ask for a login.
    let start = if substate_client::remote::configured(home.path())? {
        "substate start --session NAME"
    } else {
        "substate start"
    };
    writeln!(
        io::stdout(),
        "Tracking this repository. Run {start} to begin."
    )?;
    offer(&home)
}

/// Offer the line that has every session use Substate, once: a no holds in
/// every repository.
fn offer(home: &Home) -> io::Result<()> {
    let marker = home.path().join(substate_client::remote::OFFERED);
    // Tracking worked, whatever can be read of the user's instructions.
    let files = crate::skills::unmentioned().unwrap_or_default();
    if files.is_empty() || marker.try_exists()? {
        return Ok(());
    }
    let files: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
    writeln!(
        io::stdout(),
        "\nAgents often skip Substate unless their instructions mention it. Ask the user, as a \
question of its own, whether to add this line to {}, which covers all their repositories. Add \
it only if they say yes:\n\n{}",
        files.join(" and "),
        crate::skills::LINE
    )?;
    // Only once it was said.
    fs::write(marker, "")
}

/// `substate ignore`: the user doesn't want Substate here, for now.
pub fn ignore() -> io::Result<()> {
    let (home, repository) = current()?;
    record(&home, &repository, IGNORED)?;
    writeln!(
        io::stdout(),
        "Ignoring this repository. Run substate track to start tracking it."
    )
}

/// Before a session starts: only in a repository the user chose to track.
/// Outside a Git repository, start reports its own error.
pub fn check() -> io::Result<()> {
    let Ok((home, repository)) = current() else {
        return Ok(());
    };
    match decision(&home, &repository)? {
        Decision::Tracked => Ok(()),
        Decision::Ignored => Err(io::Error::other(IGNORING)),
        Decision::Undecided => Err(io::Error::other(UNDECIDED)),
    }
}
