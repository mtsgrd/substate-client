//! The client updating itself: a process of its own, which no command waits
//! for. The service or a clock only says when to look. What is installed is
//! decided here, as for `substate update`: a newer release, signed by us.
use super::{
    CURRENT, Download, Home, UPDATES, compatible, daemon, daemons, installation, release, switch,
    trusted, version,
};
use crate::{fixture_mode, runtime, skills};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// What the client runs itself with to update, and what the version before
/// runs the new one with, so neither may change.
pub(crate) const AUTO: &str = "--auto-update";
pub(crate) const SETTLE: &str = "--after-update";

/// Held by the one update that runs.
const LOCK: &str = "update.lock";
/// When a start last looked for a release, as the file's time.
const LOOKED: &str = "update.looked";
/// Three times a day, the user's choice of 26 Dec 2026.
const EVERY: Duration = Duration::from_secs(8 * 60 * 60);

/// A test build never updates itself but in a test of that, which signs a
/// release of its own.
fn able() -> io::Result<bool> {
    let released = !cfg!(debug_assertions) || std::env::var_os("SUBSTATE_RELEASE_KEY").is_some();
    Ok(released && !fixture_mode()?)
}

fn launch(home: &Home, target: Option<&str>) -> io::Result<std::process::Child> {
    Command::new(runtime::installed()?)
        .arg(AUTO)
        .args(target)
        .env("SUBSTATE_HOME", home.path())
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// The service says that this release is out. It says so again each time the
/// daemon connects, so each is tried once: the next start looks anyway.
pub(crate) fn released(target: &str) {
    static TRIED: Mutex<String> = Mutex::new(String::new());
    let newer = version(target).is_ok_and(|new| version(CURRENT).is_ok_and(|now| new > now));
    let mut tried = TRIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !newer || *tried == target || !able().unwrap_or(false) {
        return;
    }
    target.clone_into(&mut tried);
    drop(tried);
    if let Ok(home) = Home::base().and_then(Home::shared)
        && !home.off(UPDATES).unwrap_or(true)
        && let Ok(mut child) = launch(&home, Some(target))
    {
        // The daemon outlives it, unless the update restarts the daemon.
        std::thread::spawn(move || child.wait());
    }
}

/// A session started: look for a release if no start has for a while. The
/// session never waits for that, nor hears that it failed.
pub(crate) fn started() {
    let _ = (|| {
        if !able()? {
            return Ok(());
        }
        let home = Home::base()?;
        if home.off(UPDATES)? || !due(&home.path().join(LOOKED))? {
            return Ok(());
        }
        launch(&home, None).map(|_| ())
    })();
}

/// Whether it is time to look again, which starts the time to the next.
fn due(looked: &Path) -> io::Result<bool> {
    let age = looked
        .metadata()
        .and_then(|file| file.modified())
        .ok()
        // A time still to come is a clock that was put back.
        .and_then(|at| at.elapsed().ok());
    if age.is_some_and(|age| age < EVERY) {
        return Ok(false);
    }
    fs::write(looked, CURRENT)?;
    Ok(true)
}

/// `substate --auto-update [VERSION]`: install that release, or the latest,
/// if it is newer, then have the client that is there now settle in.
pub(crate) fn auto(target: Option<&str>) -> io::Result<()> {
    // Outlive the terminal or the agent's command that started the session.
    let _ = rustix::process::setsid();
    let home = Home::base()?;
    if home.off(UPDATES)? {
        return Ok(());
    }
    let path = installation()?;
    let lock = home.lock_file(LOCK)?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let dir = path.parent().expect("installation has a directory");
    let target = match target {
        Some(target) => target.to_owned(),
        None => release(dir)?,
    };
    if version(&target)? > version(CURRENT)? {
        let active = File::open(&path)?;
        let download = Download::verified(dir, &target)?;
        install(&active, &path, &download.0.join("substate"), home.path())?;
    }
    let settled = Command::new(&path).arg(SETTLE).status()?;
    if !settled.success() {
        return Err(io::Error::other("the update is installed but not in use"));
    }
    Ok(())
}

/// Unlike the update a person asks for, this waits for running jobs, leaves
/// nothing staged for anyone to act on and keeps one former client, not all.
fn install(active: &File, path: &Path, candidate: &Path, base: &Path) -> io::Result<()> {
    if !compatible(candidate) {
        return Err(io::Error::other("the release requires a manual upgrade"));
    }
    active.lock()?;
    daemons(base)?;
    let former = path.with_extension("previous");
    let kept = switch(active, path, candidate)?;
    if kept != former
        && former
            .symlink_metadata()
            .is_ok_and(|file| file.is_file() && trusted(&file))
    {
        fs::rename(kept, former)?;
    }
    Ok(())
}

/// `substate --after-update`: the new client brings the guides up to date
/// and replaces the older daemons. Sessions that live only in a daemon's
/// memory would be lost with it, so such a daemon runs on.
pub(crate) fn settle() -> io::Result<()> {
    let _ = skills::refresh();
    let mut older = vec![];
    for home in Home::installed(Home::base()?.path())? {
        if !home.is_local()
            && let Ok(Some(running)) = daemon(&home)
            && version(&running)? < version(CURRENT)?
        {
            older.push(home);
        }
    }
    if older.is_empty() {
        return Ok(());
    }
    // A job that began since the switch goes on with the daemon it has.
    let active = File::open(runtime::installed()?)?;
    active.lock()?;
    // One that can't restart leaves the others to.
    let restarted: Vec<_> = older.iter().map(Home::restart).collect();
    restarted.into_iter().try_for_each(|done| done.map(|_| ()))
}

/// `substate update --auto [on|off]`.
pub(crate) fn choose(words: &[&str]) -> io::Result<()> {
    let home = Home::base()?;
    match words {
        [] => {}
        [state] => home.turn(UPDATES, *state != runtime::OFF)?,
        _ => return Err(io::Error::other(crate::HELP)),
    }
    writeln!(
        io::stdout(),
        "{}",
        if home.off(UPDATES)? {
            "Substate doesn't update itself. Run substate update for the latest release."
        } else {
            "Substate updates itself when a release is out. To stop that: substate update --auto off"
        }
    )
}

#[cfg(test)]
mod tests;
