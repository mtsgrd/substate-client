//! A signal is eligible for at most one explanation per active session.
//! Worktree and preference evidence can affect delivery, never authorisation.
use std::collections::BTreeMap;
use substate_protocol::{
    SessionId, WorkingSet,
    routing::{Decision, Report, Rule},
};

pub fn matches(rule: &Rule, source: &str, key: &str) -> bool {
    if rule.source != source {
        return false;
    }
    let mut segments = key.split('/');
    for pattern in rule.pattern.split('/') {
        let Some(segment) = segments.next() else {
            return false;
        };
        match pattern {
            "**" => return true,
            "*" => (),
            _ if pattern != segment => return false,
            _ => (),
        }
    }
    segments.next().is_none()
}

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

pub fn decide(
    report: &Report,
    work: &WorkingSet,
    rules: &[Rule],
    repeated: bool,
    owns: bool,
) -> Decision {
    if report.signal.is_none() {
        return Decision::Silent;
    }
    let mut asked = false;
    for rule in rules
        .iter()
        .filter(|rule| matches(rule, &report.source, &report.key))
    {
        if rule.mute {
            return Decision::Muted;
        }
        asked = true;
    }
    if repeated {
        return Decision::Repeat;
    }
    if asked {
        return Decision::Asked;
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
    use super::*;
    use substate_protocol::routing::Operation;

    #[test]
    fn patterns_are_bounded_by_source_and_segments() {
        let mut rule = Rule {
            source: "s1".into(),
            pattern: "alert/*/19/**".into(),
            mute: false,
        };
        let valid = |rule: &Rule| {
            Operation::Set {
                rule: rule.clone(),
                enabled: true,
            }
            .validate()
            .is_ok()
        };
        assert!(valid(&rule));
        assert!(matches(&rule, "s1", "alert/sentry/19/42"));
        assert!(matches(&rule, "s1", "alert/custom/19/a/b"));
        assert!(!matches(&rule, "s2", "alert/custom/19/a"));
        assert!(!matches(&rule, "s1", "alert/custom/190/a"));
        assert!(!matches(&rule, "s1", "alert/custom/19"));
        for bad in ["**", "x/**/z", "x/*z", "/abc", "x//", "x/"] {
            rule.pattern = bad.into();
            assert!(!valid(&rule));
        }
    }
}
