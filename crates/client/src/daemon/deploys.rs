//! Holds a deploy that is no news to a session: one without work it landed,
//! or with only work it has been told is live. The service says what the
//! session landed; whether a deploy holds it is Git's to say, and only this
//! computer has a checkout. A held deploy rides along with the next wake.
use std::collections::BTreeMap;
use std::path::Path;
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
        let answer = substate_observation::contains(root, landed, commit)?;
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
            failures: vec![],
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
                standing: false,
                no_deploy: false,
                detail: None,
                link: None,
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

    /// Whether each deploy wakes a session that landed `landed`, one after
    /// another, hearing those that do.
    fn woken<const N: usize>(deploys: [(&str, bool, &[&str]); N]) -> [bool; N] {
        let mut heard = BTreeMap::new();
        deploys.map(|(commit, live, landed)| {
            let mut batch = deploy(commit, live, landed);
            history().hold(&mut batch, Path::new("/"), &heard);
            if batch.wakes() {
                printed(&batch, &mut heard);
            }
            batch.wakes()
        })
    }

    #[test]
    fn a_session_still_to_land_is_not_woken_by_deploys() {
        assert_eq!(woken([("2", true, &[]), ("2", false, &[])]), [false; 2]);
    }

    #[test]
    fn a_failed_deploy_of_its_work_wakes_and_so_does_the_one_that_succeeds() {
        let deploys = [("3", false), ("4", true), ("5", true)];
        let woken = woken(deploys.map(|(commit, live)| (commit, live, &["2"][..])));
        assert_eq!(woken, [true, true, false]);
    }

    #[test]
    fn each_landing_is_said_to_be_live_once() {
        // The next landing isn't out yet, then it is.
        let next = &["1", "2", "4"][..];
        let woken = woken([
            ("2", true, &["1", "2"]),
            ("3", true, next),
            ("5", true, next),
        ]);
        assert_eq!(woken, [true, false, true]);
    }
}
