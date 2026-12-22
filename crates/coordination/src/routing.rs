//! Who a key about a branch and a commit wakes.
use substate_protocol::{SessionId, WorkingSet};

/// The one owner rule: the one active session on this branch whose HEAD is
/// this commit. Two worktrees there cannot identify a single owner; one on
/// an older commit does not stand in the way. Webhooks, integrations and
/// GitHub all use it. An explicit watch still works on any session.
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

#[cfg(test)]
mod tests {
    use substate_protocol::roles::Selector;

    #[test]
    fn role_keys_are_bounded_by_segments() {
        let mut when = Selector {
            key: "alert/*/19/**".into(),
            is: None,
        };
        assert!(when.validate().is_ok());
        assert!(when.matches("alert/sentry/19/42"));
        assert!(when.matches("alert/custom/19/a/b"));
        assert!(!when.matches("alert/custom/190/a"));
        assert!(!when.matches("alert/custom/19"));
        // The value it waits for is compared as JSON.
        when.is = Some(serde_json::json!({"state": "red"}));
        assert!(when.takes(&serde_json::json!({"state": "red"})));
        assert!(!when.takes(&serde_json::json!("red")));
        // A role can cover every key.
        when.key = "**".into();
        assert!(when.validate().is_ok() && when.matches("alert/custom/19"));
        for bad in ["x/**/z", "x/*z", "/abc", "x//", "x/"] {
            when.key = bad.into();
            assert!(when.validate().is_err());
        }
    }
}
