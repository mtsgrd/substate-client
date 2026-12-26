//! Typed GitHub facts. Only the authenticated service ingress constructs Change.
//! A working tree's GitContext is evidence, never authority.
use crate::Lines;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitContext {
    pub slug: String,
    pub branch: Option<String>,
    pub head: String,
    pub upstream_head: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Unknown,
    Pending,
    Passed,
    Failed,
    Red,
    Green,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    pub repository_id: u64,
    pub installation_id: u64,
    pub slug: String,
    pub default_branch: String,
    pub change: Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Push {
        branch: String,
        before: String,
        head: String,
        files: BTreeMap<String, Option<Vec<Lines>>>,
    },
    Check {
        branch: String,
        head: String,
        name: String,
        status: Status,
        updated_at: u64,
        /// The first place a failed check points at, as `PATH line N`.
        at: Option<String>,
    },
    Review(Review),
    Pull {
        number: u64,
        branch: String,
        state: Pull,
        link: String,
    },
    Revoked,
    Renamed,
}

/// A submitted review of a pull request from a branch of the repository. It
/// never holds what the review says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    pub pull: u64,
    pub branch: String,
    pub commit: String,
    pub by: String,
    pub bot: bool,
    pub verdict: Verdict,
    pub link: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    /// Taken back, by whoever can on GitHub.
    Dismissed,
}

/// Where a pull request is on its way in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pull {
    Queued,
    /// It fell out of the merge queue, for GitHub's reason.
    Left(String),
    /// Merged or closed: nothing more to say of it.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    State { key: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: String,
    pub head: String,
    pub status: Status,
    pub position: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Lines you changed also changed on the branch: it wakes you.
    Landed,
    /// The default branch your work is built on is red: a note.
    Red,
    /// It recovered: a note.
    Green,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub position: u64,
    pub kind: Kind,
    pub head: String,
    pub branch: String,
    pub path: Option<String>,
    pub lines: Option<Lines>,
}

impl GitContext {
    pub fn valid_slug(slug: &str) -> bool {
        slug.len() <= 256
            && slug.split_once('/').is_some_and(|(owner, repo)| {
                let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
                !owner.is_empty()
                    && owner.bytes().all(valid)
                    && !matches!(repo, "" | "." | "..")
                    && repo.bytes().all(|b| valid(b) || b == b'.')
            })
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if !Self::valid_slug(&self.slug)
            || !crate::is_object_id(&self.head)
            || self
                .upstream_head
                .as_deref()
                .is_some_and(|head| !crate::is_object_id(head))
            || self
                .branch
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 1024 || s.contains(char::is_control))
        {
            return Err("invalid git context");
        }
        Ok(())
    }
}

#[test]
fn rejects_urls_and_untrusted_git_metadata() {
    for (slug, upstream_head, valid) in [
        ("owner/repo", None, true),
        ("https://github.com/owner/repo", None, false),
        ("owner/repo", Some("HEAD".into()), false),
    ] {
        let git = GitContext {
            slug: slug.into(),
            head: "a".repeat(40),
            branch: None,
            upstream_head,
        };
        assert_eq!(git.validate().is_ok(), valid, "{git:?}");
    }
}
