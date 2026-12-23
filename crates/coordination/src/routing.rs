//! Who a key about a branch and a commit wakes.
use substate_protocol::{SessionId, WorkingSet};

/// The one owner rule: the one active session on this branch whose HEAD is
/// this commit. Two worktrees there cannot identify a single owner; one on
/// an older commit does not stand in the way. Integrations and GitHub
/// both use it. An explicit watch still works on any session.
pub fn owner<'a>(
    branch: &str,
    commit: &str,
    sessions: impl IntoIterator<Item = (&'a SessionId, &'a WorkingSet)>,
) -> Option<&'a SessionId> {
    let mut candidates = sessions.into_iter().filter(|(_, work)| {
        work.git
            .as_ref()
            .is_some_and(|git| git.branch.as_deref() == Some(branch) && git.head == commit)
    });
    let (id, _) = candidates.next()?;
    candidates.next().is_none().then_some(id)
}
