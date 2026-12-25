//! Drops the notice of a landing the session's own work already holds: it
//! made those commits, or has rebased onto them, so there is no new base to
//! review. The service knows only the session's HEAD, which is past the
//! landed commit once it has gone on to its next branch; Git here knows more.
use std::collections::BTreeMap;
use substate_protocol::{Batch, Told, github::Kind};

/// `held` says whether the session's HEAD has a commit in its history. It
/// is asked once for each landing.
pub(super) fn drop_own(batch: &mut Batch, held: impl Fn(&str) -> bool) {
    let mut answers = BTreeMap::new();
    batch.keys.retain_mut(|key| {
        let any = !key.told.is_empty();
        key.told.retain(|told| match told {
            Told::GitHub(n) if n.kind == Kind::Landed => !*answers
                .entry(n.head.clone())
                .or_insert_with(|| held(&n.head)),
            _ => true,
        });
        // A key that told only of those has nothing left to say.
        !any || !key.told.is_empty()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::github::Notice;

    fn told(kind: Kind, head: &str) -> Told {
        Told::GitHub(Notice {
            position: 1,
            kind,
            head: head.into(),
            branch: "main".into(),
            path: None,
            lines: None,
        })
    }

    /// What is left of landings at these heads for a session that has `own`.
    fn left(heads: &[&str]) -> Batch {
        let landings = heads.iter().map(|head| told(Kind::Landed, head)).collect();
        let mut batch = Batch::told("a", 1, landings);
        drop_own(&mut batch, |commit| commit == "own");
        batch
    }

    #[test]
    fn a_landing_the_session_has_is_dropped_with_its_key() {
        assert!(left(&["own", "own"]).keys.is_empty());
    }

    #[test]
    fn a_landing_the_session_lacks_is_kept() {
        let others = Batch::told("a", 1, vec![told(Kind::Landed, "other")]);
        assert_eq!(left(&["own", "other"]), others);
    }

    #[test]
    fn a_red_branch_the_session_is_built_on_is_still_told() {
        let red = Batch::told("a", 1, vec![told(Kind::Red, "own")]);
        let mut batch = red.clone();
        drop_own(&mut batch, |_| true);
        assert_eq!(batch, red);
    }
}
