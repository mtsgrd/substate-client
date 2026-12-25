//! What GitHub says of a repository whose default branch is `trunk`.
use substate_protocol::github::{Change, Fact, Pull, Review, Status, Verdict};

pub const SLUG: &str = "org/repo";

#[must_use]
pub fn fact(change: Change) -> Fact {
    Fact {
        repository_id: 1,
        installation_id: 2,
        slug: SLUG.into(),
        default_branch: "trunk".into(),
        change,
    }
}

/// The branch moved from `before` to `head`, changing lines 2–6 of `paths`.
#[must_use]
pub fn push(branch: &str, before: &str, head: &str, paths: &[&str]) -> Fact {
    fact(Change::Push {
        branch: branch.into(),
        before: before.into(),
        head: head.into(),
        files: crate::files(paths, 2..=6),
    })
}

/// The check `ci` of a branch's head, as of `updated_at`.
#[must_use]
pub fn check(branch: &str, head: &str, status: Status, updated_at: u64) -> Fact {
    named_check("ci", branch, head, status, updated_at)
}

#[must_use]
pub fn named_check(name: &str, branch: &str, head: &str, status: Status, updated_at: u64) -> Fact {
    fact(Change::Check {
        branch: branch.into(),
        head: head.into(),
        name: name.into(),
        status,
        updated_at,
        at: None,
    })
}

/// A review of pull request 12, from `Topic/Login`.
#[must_use]
pub fn review(id: u64, by: &str, verdict: Verdict) -> Fact {
    fact(Change::Review(Review {
        id,
        pull: 12,
        branch: "Topic/Login".into(),
        commit: "a".into(),
        by: by.into(),
        bot: by.ends_with("[bot]"),
        verdict,
        link: format!("https://github.com/{SLUG}/pull/12#pullrequestreview-{id}"),
    }))
}

/// Pull request 12, from `topic`, is now this.
#[must_use]
pub fn pull(state: Pull) -> Fact {
    fact(Change::Pull {
        number: 12,
        branch: "topic".into(),
        state,
        link: format!("https://github.com/{SLUG}/pull/12"),
    })
}
