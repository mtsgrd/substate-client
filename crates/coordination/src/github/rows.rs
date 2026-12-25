//! What a forge said of a repository, as rows a database keeps: one for each branch and each
//! open pull request, so that one event writes only what it changed. Nothing here is GitHub's
//! alone. Another forge's facts give the same rows.
use super::{State, checks, pulls};
use std::collections::BTreeMap;
use substate_protocol::SessionId;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    /// None before the forge has told of the repository, or once access is gone.
    pub default_branch: Option<String>,
    pub health_position: u64,
    pub informed: Vec<String>,
    pub branches: BTreeMap<String, Branch>,
    pub pulls: BTreeMap<u64, Pull>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch {
    pub head: Option<String>,
    pub position: u64,
    /// As JSON, each of the latest commits pushed with its checks.
    pub pushes: String,
    /// The latest last.
    pub superseded: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pull {
    pub branch: String,
    /// As JSON, by reviewer.
    pub reviews: String,
    pub queue_link: Option<String>,
    /// Why it left the queue, if it did.
    pub queue_left: Option<String>,
}

impl State {
    /// # Errors
    /// Fails if a row cannot be written as JSON.
    pub fn rows(&self) -> serde_json::Result<Rows> {
        let branches = self.branches.iter().map(|(name, branch)| {
            let row = Branch {
                head: branch.head.clone(),
                position: branch.position,
                pushes: serde_json::to_string(&branch.pushes)?,
                superseded: branch.superseded.clone(),
            };
            Ok((name.clone(), row))
        });
        let pulls = self.pulls.iter().map(|(number, pull)| {
            let place = pull.queue.as_ref();
            let row = Pull {
                branch: pull.branch.clone(),
                reviews: serde_json::to_string(&pull.reviews)?,
                queue_link: place.map(|place| place.link.clone()),
                queue_left: place.and_then(|place| place.left.clone()),
            };
            Ok((*number, row))
        });
        Ok(Rows {
            default_branch: Some(self.default_branch.clone()).filter(|name| !name.is_empty()),
            health_position: self.health_position,
            informed: self.informed.iter().map(|id| id.0.clone()).collect(),
            branches: branches.collect::<serde_json::Result<_>>()?,
            pulls: pulls.collect::<serde_json::Result<_>>()?,
        })
    }

    /// The state these rows were made from.
    ///
    /// # Errors
    /// Fails if a row does not read.
    pub fn from_rows(rows: &Rows) -> serde_json::Result<Self> {
        let branches = rows.branches.iter().map(|(name, row)| {
            let branch = checks::Branch {
                head: row.head.clone(),
                position: row.position,
                pushes: serde_json::from_str(&row.pushes)?,
                superseded: row.superseded.clone(),
            };
            Ok((name.clone(), branch))
        });
        let pulls = rows.pulls.iter().map(|(number, row)| {
            let pull = pulls::Pull {
                branch: row.branch.clone(),
                reviews: serde_json::from_str(&row.reviews)?,
                queue: row.queue_link.clone().map(|link| pulls::Place {
                    left: row.queue_left.clone(),
                    link,
                }),
            };
            Ok((*number, pull))
        });
        Ok(Self {
            default_branch: rows.default_branch.clone().unwrap_or_default(),
            health_position: rows.health_position,
            informed: rows.informed.iter().cloned().map(SessionId).collect(),
            branches: branches.collect::<serde_json::Result<_>>()?,
            pulls: pulls.collect::<serde_json::Result<_>>()?,
        })
    }
}
