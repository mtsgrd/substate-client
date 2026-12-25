//! Who a key about a branch and a commit wakes.
use std::collections::BTreeMap;
use substate_protocol::{SessionId, WorkingSet, keys::About};

/// The one owner rule: the one active session on this branch whose HEAD is
/// this commit. Two worktrees there cannot identify a single owner; one on
/// an older commit does not stand in the way. Integrations and GitHub
/// both use it. An explicit watch still works on any session.
pub fn owner<'a>(
    branch: &str,
    commit: &str,
    sessions: impl IntoIterator<Item = (&'a SessionId, &'a WorkingSet)>,
) -> Option<&'a SessionId> {
    let mut candidates = sessions
        .into_iter()
        .filter(|(_, work)| place(work) == Some((branch, commit)));
    let (id, _) = candidates.next()?;
    candidates.next().is_none().then_some(id)
}

/// The one active session on this branch, wherever its HEAD is: a review
/// arrives long after the push it is about. Two there can't be told apart.
fn on<'a>(
    branch: &str,
    sessions: impl IntoIterator<Item = (&'a SessionId, &'a WorkingSet)>,
) -> Option<&'a SessionId> {
    let mut there = sessions
        .into_iter()
        .filter(|(_, work)| place(work).is_some_and(|(there, _)| there == branch));
    let (id, _) = there.next()?;
    there.next().is_none().then_some(id)
}

/// The session a change is for.
#[must_use]
pub fn reached<'a>(
    about: &About,
    sessions: &'a BTreeMap<SessionId, WorkingSet>,
) -> Option<&'a SessionId> {
    match about {
        About::Head(branch, commit) => owner(branch, commit, sessions),
        About::Branch(branch) | About::Note(branch) => on(branch, sessions),
    }
}

/// The branch a session is on and its HEAD. A checkout says both outright
/// only for GitHub. For any other host, its newest commit beyond the base is
/// its HEAD, and without one it sits on the base.
fn place(work: &WorkingSet) -> Option<(&str, &str)> {
    if let Some(git) = &work.git {
        return Some((git.branch.as_deref()?, &git.head));
    }
    let head = work.commits.first().unwrap_or(&work.base);
    Some((work.branch.as_deref()?, head))
}
