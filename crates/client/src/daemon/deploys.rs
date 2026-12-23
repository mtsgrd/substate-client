//! Holds a deploy that is no news to a session: one without work it landed,
//! or with only work it has been told is live. The service says what the
//! session landed; whether a deploy holds it is Git's to say, and only this
//! computer has a checkout. A held deploy rides along with the next wake.
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use substate_protocol::{Batch, keys::Kind};

/// Answers kept before starting over, far more than one day's deploys.
const KEPT: usize = 4096;

#[derive(Default)]
pub(super) struct Deploys {
    /// Whether the first commit is in the second. Commits never change, so
    /// neither does an answer.
    answers: BTreeMap<(String, String), bool>,
}

impl Deploys {
    /// Make each deploy that is no news to the session a note. `live` is
    /// each key's commit as the session was last told it. A deploy Git
    /// can't judge here, as one not yet fetched, still wakes.
    pub fn hold(&mut self, batch: &mut Batch, root: &Path, live: &BTreeMap<String, String>) {
        for notice in &mut batch.keys {
            let (Some(deploy), Some(commit)) = (&notice.deploy, &notice.commit) else {
                continue;
            };
            let told = live.get(&notice.key);
            let news = deploy.landed.iter().any(|landed| {
                !told.is_some_and(|told| self.holds(root, landed, told) == Some(true))
                    && self.holds(root, landed, commit) != Some(false)
            });
            if !news {
                notice.kind = Kind::Noted;
            }
        }
    }

    /// Whether `landed` is in `commit`, or None if this checkout lacks one.
    fn holds(&mut self, root: &Path, landed: &str, commit: &str) -> Option<bool> {
        if landed == commit {
            return Some(true);
        }
        let pair = (landed.to_owned(), commit.to_owned());
        if let Some(answer) = self.answers.get(&pair) {
            return Some(*answer);
        }
        let status = substate_observation::git(root)
            .args(["merge-base", "--is-ancestor", landed, commit])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        let answer = match status.code()? {
            0 => true,
            1 => false,
            _ => return None,
        };
        if self.answers.len() >= KEPT {
            self.answers.clear();
        }
        self.answers.insert(pair, answer);
        Some(answer)
    }
}

/// Remember what the session has now been told is live. A failed deploy
/// put nothing live, so the one that succeeds after it is still news.
pub(super) fn printed(batch: &Batch, live: &mut BTreeMap<String, String>) {
    for notice in &batch.keys {
        if let (Some(deploy), Some(commit)) = (&notice.deploy, &notice.commit)
            && deploy.live
        {
            live.insert(notice.key.clone(), commit.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::keys::{Deploy, Notice};

    const KEY: &str = "deploy/web";

    /// A deploy of `commit` to a session that landed `landed`, with the
    /// answers Git would give.
    fn deploy(commit: &str, live: bool, landed: &[&str]) -> Batch {
        let landed = landed.iter().map(|c| (*c).to_owned()).collect();
        Batch {
            position: 1,
            keys: vec![Notice {
                position: 1,
                key: KEY.into(),
                status: "deployed".into(),
                kind: Kind::Changed,
                commit: Some(commit.into()),
                told: vec![],
                messages: vec![],
                deploy: Some(Deploy { live, landed }),
            }],
        }
    }

    /// Commits are "1", "2" and so on, each holding the ones before it.
    fn history() -> Deploys {
        let mut deploys = Deploys::default();
        for a in 1..=5 {
            for b in 1..=5 {
                deploys
                    .answers
                    .insert((a.to_string(), b.to_string()), a <= b);
            }
        }
        deploys
    }

    fn wakes(batch: &mut Batch, live: &BTreeMap<String, String>) -> bool {
        history().hold(batch, Path::new("/"), live);
        batch.wakes()
    }

    #[test]
    fn a_session_still_to_land_is_not_woken_by_deploys() {
        assert!(!wakes(&mut deploy("2", true, &[]), &BTreeMap::new()));
        assert!(!wakes(&mut deploy("2", false, &[]), &BTreeMap::new()));
    }

    #[test]
    fn a_failed_deploy_of_its_work_wakes_and_so_does_the_one_that_succeeds() {
        let mut live = BTreeMap::new();
        let mut failed = deploy("3", false, &["2"]);
        assert!(wakes(&mut failed, &live));
        printed(&failed, &mut live);
        let mut fixed = deploy("4", true, &["2"]);
        assert!(wakes(&mut fixed, &live));
        printed(&fixed, &mut live);
        assert!(!wakes(&mut deploy("5", true, &["2"]), &live));
    }

    #[test]
    fn each_landing_is_said_to_be_live_once() {
        let mut live = BTreeMap::new();
        let mut first = deploy("2", true, &["1", "2"]);
        assert!(wakes(&mut first, &live));
        printed(&first, &mut live);
        // The next landing isn't out yet, then it is.
        assert!(!wakes(&mut deploy("3", true, &["1", "2", "4"]), &live));
        assert!(wakes(&mut deploy("5", true, &["1", "2", "4"]), &live));
    }
}
