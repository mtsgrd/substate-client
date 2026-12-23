//! Keep paths, remote names, URLs and raw Git errors out of CLI and IPC replies.
use std::io;
use std::path::{Path, PathBuf};
use substate_observation::{SetupIssue, setup_issue};
use substate_protocol::RepositoryId;

pub(super) fn discover(dir: &Path) -> Result<(PathBuf, RepositoryId), &'static str> {
    substate_observation::discover(dir).map_err(|_| {
        "expected a Git worktree. Check `git --version` and `git status`, then retry inside a checkout."
    })
}

/// The checkout a command runs in: its current directory's worktree.
pub(super) fn checkout() -> io::Result<(PathBuf, RepositoryId)> {
    discover(&std::env::current_dir()?).map_err(io::Error::other)
}

pub(super) fn watch_error(error: &io::Error) -> &'static str {
    match setup_issue(error) {
        Some(SetupIssue::RemoteChoice) => {
            "multiple remotes or invalid substate.remote. Use `git remote` to choose a name. \
             For example, run `git config --local --replace-all substate.remote origin` for origin. \
             With no remotes, run `git config --local --unset-all substate.remote`. Then retry."
        }
        Some(SetupIssue::RemoteHead) => {
            "the remote default branch is missing or invalid (for example, origin/HEAD). \
             For a trusted remote, run `git fetch origin` then `git remote set-head origin --auto`. \
             Replace origin with your selected remote and retry."
        }
        Some(SetupIssue::LocalMain) => {
            "with no remote, Substate needs a local main branch. Run `git branch main BASE` \
             with the intended comparison commit in place of BASE, then retry."
        }
        Some(SetupIssue::NoCommit) => {
            "HEAD has no commit. Check out an existing branch with history or make the first commit, then retry."
        }
        Some(SetupIssue::NoMergeBase) => {
            "Git found no common ancestor with the comparison branch. Check the selected remote and default branch. \
             For a shallow clone, fetch more history from the trusted remote, then retry."
        }
        None if error.kind() == io::ErrorKind::InvalidData => {
            "cannot read Git changes. Check `git status` for unsupported paths. \
             Use UTF-8 filenames without control characters or backslashes and retry."
        }
        None => {
            "cannot watch Git worktree. Check `git status`, read permissions and file watch limits, then retry."
        }
    }
}
