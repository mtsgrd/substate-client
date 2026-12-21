//! A signal is eligible for at most one explanation per active session.
//! Worktree and preference evidence can affect delivery, never authorisation.
use std::collections::BTreeMap;
use substate_protocol::{
    SessionId, WorkingSet,
    routing::{Decision, Report},
};

/// A branch shared by two worktrees cannot identify a single owner.
/// An explicit wait still works on either of those sessions.
pub fn unique_owner<'a>(
    report: &Report,
    sessions: &'a BTreeMap<SessionId, WorkingSet>,
) -> Option<&'a SessionId> {
    owner(report.branch.as_ref()?, report.commit.as_ref()?, sessions)
}

/// The one active session on this branch, when its HEAD is this commit. A
/// signed status that names both uses the same rule as an integration report.
pub fn owner<'a>(
    branch: &str,
    commit: &str,
    sessions: &'a BTreeMap<SessionId, WorkingSet>,
) -> Option<&'a SessionId> {
    substate_protocol::checks::validate_commit(commit).ok()?;
    let mut candidates = sessions.iter().filter(|(_, work)| {
        work.git.as_ref().and_then(|git| git.branch.as_deref()) == Some(branch)
    });
    let (id, work) = candidates.next()?;
    (candidates.next().is_none() && work.git.as_ref()?.head == commit).then_some(id)
}

pub fn decide(report: &Report, work: &WorkingSet, repeated: bool, owns: bool) -> Decision {
    if report.signal.is_none() {
        return Decision::Silent;
    }
    if repeated {
        return Decision::Repeat;
    }
    if owns {
        return Decision::Yours;
    }
    if report
        .paths
        .iter()
        .any(|path| work.files.contains_key(path))
    {
        return Decision::Touching;
    }
    Decision::NoMatch
}

#[cfg(test)]
mod tests {
    use substate_protocol::roles::Selector;

    #[test]
    fn role_keys_are_bounded_by_segments() {
        let mut when = Selector {
            key: "alert/*/19/**".into(),
            equals: None,
        };
        assert!(when.validate().is_ok());
        assert!(when.matches("alert/sentry/19/42"));
        assert!(when.matches("alert/custom/19/a/b"));
        assert!(!when.matches("alert/custom/190/a"));
        assert!(!when.matches("alert/custom/19"));
        for bad in ["**", "x/**/z", "x/*z", "/abc", "x//", "x/"] {
            when.key = bad.into();
            assert!(when.validate().is_err());
        }
    }
}
