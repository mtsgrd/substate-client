//! The watcher owns local Git paths and emits complete snapshots only.
mod fingerprints;
mod git;
mod watch;

pub use fingerprints::{Fingerprints, HunkFingerprint};
pub use git::{SetupIssue, default_branch, repository_name, setup_issue};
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
    let mut id = [0; 16];
    getrandom04::fill(&mut id).map_err(|_| io::Error::other("cannot generate report ID"))?;
    Ok(ReportId(format!("{:032x}", u128::from_be_bytes(id))))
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
