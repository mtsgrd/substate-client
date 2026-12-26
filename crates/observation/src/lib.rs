//! The watcher owns local Git paths and emits complete snapshots only.
mod fingerprints;
mod git;
mod names;
#[cfg(test)]
mod testing;
mod watch;
#[cfg(test)]
#[path = "../../../tests/fixtures/worktrees.rs"]
mod worktrees;

pub use fingerprints::{Fingerprints, HunkFingerprint};
pub use git::{
    Place, SetupIssue, anchor, branch, contains, default_branch, follow, git, hash_object,
    isolated_git, landed, place, repository_name, run, setup_issue,
};
pub use names::{Clash, NameCheck, Other, Worktree};
use std::io;
use substate_protocol::{ReportId, WorkingSet};
pub use watch::GitObserver;
#[cfg(unix)]
pub use watch::LiveObserver;

/// Resolve the canonical worktree root and its local repository ID before
/// opt-in. Does not read changes, require a base or start a watcher.
#[cfg(unix)]
pub fn discover(
    dir: impl AsRef<std::path::Path>,
) -> io::Result<(std::path::PathBuf, substate_protocol::RepositoryId)> {
    let checkout = git::Checkout::discover(dir.as_ref())?;
    let repository = checkout.local_repository()?;
    Ok((checkout.root, repository))
}

/// Assign an opaque ID to one new submission. Reuse it for retries.
pub fn new_report_id() -> io::Result<ReportId> {
    random_id()
        .map(ReportId)
        .ok_or_else(|| io::Error::other("cannot generate report ID"))
}

/// 128 random bits as 32 lowercase hex digits: an ID no one else draws.
/// None when the system gives no randomness.
pub fn random_id() -> Option<String> {
    let mut id = [0; 16];
    getrandom04::fill(&mut id).ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(id)))
}

pub trait Observer {
    type Error;
    /// Read initially, then block until a relevant change or a required rescan.
    /// No more events means the source has closed.
    fn next_snapshot(&mut self) -> Result<Option<WorkingSet>, Self::Error>;
}

/// Deterministic source for integration scenarios, independent of a real checkout.
pub struct Snapshots(pub std::vec::IntoIter<WorkingSet>);

impl Observer for Snapshots {
    type Error = &'static str;
    fn next_snapshot(&mut self) -> Result<Option<WorkingSet>, Self::Error> {
        let next = self.0.next();
        if let Some(snapshot) = &next {
            snapshot.validate()?;
        }
        Ok(next)
    }
}
