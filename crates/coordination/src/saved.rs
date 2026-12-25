//! The coordinator as rows a database keeps, one for each session at work, so that a server
//! that starts again needs no replay of what was reported. Loading them gives a coordinator
//! that decides as the saved one would have.
use crate::{Coordinator, Files};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use substate_protocol::SessionId;

/// Raise this when a row's form changes, or when what is already saved should be decided again
/// under new rules. The server then replays what it keeps of its log once instead of reading the
/// rows, which may forget who came first. To keep that, convert them.
pub const VERSION: i32 = 1;

/// Each session's row, as JSON, by its ID.
pub type Rows = BTreeMap<String, String>;

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    name: Option<String>,
    branch: Option<String>,
    head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<Arc<str>>,
    // Every file of a session shares these two, and the checkout.
    stack: Arc<BTreeSet<String>>,
    former: Arc<BTreeSet<String>>,
    files: Files,
    /// Whom it was last told to wait for, by path.
    held: BTreeMap<String, BTreeSet<SessionId>>,
}

impl Coordinator {
    /// All that later decisions rest on. The tally and the generated paths stay out: one is
    /// taken after each change and the other is given at the start.
    ///
    /// # Errors
    /// Fails if a row cannot be written as JSON.
    pub fn saved(&self) -> serde_json::Result<Rows> {
        let mut held = BTreeMap::<_, BTreeMap<_, _>>::new();
        for ((to, path), leaders) in &self.held {
            let paths = held.entry(to).or_default();
            paths.insert(path.clone(), leaders.clone());
        }
        let ids: BTreeSet<_> = self.sessions.keys().chain(held.keys().copied()).collect();
        ids.into_iter()
            .map(|id| {
                let files = self.sessions.get(id).cloned().unwrap_or_default();
                let session = Session {
                    name: self.names.get(id).cloned(),
                    branch: self.branches.get(id).cloned(),
                    head: self.heads.get(id).cloned(),
                    checkout: files.values().next().and_then(|f| f.checkout.clone()),
                    stack: files
                        .values()
                        .next()
                        .map(|f| f.stack.clone())
                        .unwrap_or_default(),
                    former: self.former.get(id).cloned().unwrap_or_default(),
                    files,
                    held: held.remove(id).unwrap_or_default(),
                };
                Ok((id.0.clone(), serde_json::to_string(&session)?))
            })
            .collect()
    }

    /// The coordinator these rows were saved from.
    ///
    /// # Errors
    /// Fails if a row does not read.
    pub fn restore(rows: &Rows) -> serde_json::Result<Self> {
        let mut coordinator = Self::default();
        for (id, row) in rows {
            let id = SessionId(id.clone());
            let mut session: Session = serde_json::from_str(row)?;
            for (path, leaders) in session.held {
                coordinator.held.insert((id.clone(), path), leaders);
            }
            if session.files.is_empty() {
                continue;
            }
            for file in session.files.values_mut() {
                file.stack = session.stack.clone();
                file.former = session.former.clone();
                file.checkout.clone_from(&session.checkout);
            }
            if let Some(name) = session.name {
                coordinator.names.insert(id.clone(), name);
            }
            if let Some(branch) = session.branch {
                coordinator.branches.insert(id.clone(), branch);
            }
            if let Some(head) = session.head {
                coordinator.heads.insert(id.clone(), head);
            }
            coordinator.former.insert(id.clone(), session.former);
            coordinator.sessions.insert(id, session.files);
        }
        Ok(coordinator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{lines, working_set};
    use substate_protocol::{Rebased, ReportId, WorkingSet};

    /// Small numbers that look random and are the same in every run.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % sides
        }

        fn commit(&mut self) -> String {
            ["a", "b", "c", "d"][self.roll(4) as usize].repeat(40)
        }

        fn work(&mut self, position: u64) -> WorkingSet {
            let mut work = working_set(&position.to_string(), "main", BTreeMap::new());
            for path in ["one.rs", "two.rs", "Cargo.lock"] {
                if self.roll(3) == 0 {
                    continue;
                }
                let start = self.roll(20) as u32 + 1;
                let known = self.roll(5) > 0;
                let ranges = known.then(|| vec![lines(start, start + self.roll(10) as u32)]);
                work.files.insert(path.into(), ranges);
                if self.roll(3) == 0 {
                    work.origins.insert(path.into(), self.commit());
                }
                if known && self.roll(3) == 0 {
                    let moved = Rebased {
                        base: self.commit(),
                        lines: vec![lines(start + 2, start + 4)],
                    };
                    work.rebased.insert(path.into(), moved);
                }
                if known && self.roll(3) == 0 {
                    work.bases.insert(path.into(), self.commit());
                }
            }
            work.pushed = self.roll(3) == 0;
            work.checkout = (self.roll(4) == 0).then(|| "c".repeat(32));
            work.commits = (0..self.roll(3)).map(|_| self.commit()).collect();
            work.branch = (self.roll(2) == 0).then(|| format!("branch-{}", self.roll(3)));
            work.session_name = (self.roll(2) == 0).then(|| format!("Name-{}", self.roll(3)));
            work
        }
    }

    #[test]
    fn a_coordinator_reloaded_after_every_change_decides_as_one_never_stopped() {
        let mut told = 0;
        for seed in 1..=60 {
            let mut dice = Dice(seed * 7919);
            let mut kept = Coordinator::default();
            let mut reloaded = Coordinator::default();
            for position in 1..=80 {
                let id = SessionId(["a", "b", "c", "d"][dice.roll(4) as usize].into());
                let mut last = None;
                let (was, now) = if dice.roll(6) == 0 {
                    let report = ReportId(position.to_string());
                    (
                        kept.expire(&id, position, report.clone()),
                        reloaded.expire(&id, position, report),
                    )
                } else {
                    let work = dice.work(position);
                    last = Some(work.clone());
                    (
                        kept.apply(&id, position, work.clone()),
                        reloaded.apply(&id, position, work),
                    )
                };
                assert_eq!(was, now, "seed {seed}, position {position}");
                told += was.len();
                let rows = reloaded.saved().unwrap();
                assert_eq!(rows, kept.saved().unwrap());
                // The server leaves a repeated report out: it would change nothing.
                if let Some(work) = last {
                    let mut again = kept.clone();
                    assert_eq!(again.apply(&id, position + 1, work), []);
                    assert_eq!(again.saved().unwrap(), rows, "seed {seed}, {position}");
                }
                reloaded = Coordinator::restore(&rows).unwrap();
            }
        }
        // Enough happened for the comparison to mean something.
        assert!(told > 5_000, "{told}");
    }

    /// If this fails, rows already saved no longer read, or read as something else: raise
    /// [`VERSION`] with it.
    #[test]
    fn a_saved_row_keeps_its_form() {
        let mut coordinator = Coordinator::default();
        let work = |report: &str, pushed| WorkingSet {
            pushed,
            commits: vec!["c1".into()],
            branch: Some("login".into()),
            session_name: Some("Login".into()),
            origins: [("a.rs".to_owned(), "c1".to_owned())].into(),
            rebased: [(
                "a.rs".to_owned(),
                Rebased {
                    base: "next".into(),
                    lines: vec![lines(3, 4)],
                },
            )]
            .into(),
            ..working_set(
                report,
                "main",
                [
                    ("a.rs".to_owned(), Some(vec![lines(1, 2)])),
                    ("b.bin".to_owned(), None),
                    ("Cargo.lock".to_owned(), None),
                ]
                .into(),
            )
        };
        coordinator.apply(&SessionId("ahead".into()), 1, work("1", true));
        let mut behind = work("2", false);
        behind.commits = vec!["c0".into()];
        behind.origins.clear();
        coordinator.apply(&SessionId("behind".into()), 2, behind.clone());
        behind.commits = vec!["c2".into()];
        coordinator.apply(&SessionId("behind".into()), 3, behind);
        assert_eq!(coordinator.saved().unwrap()["behind"], FORM);
        assert_eq!(VERSION, 1, "say here what the form is now");
    }

    const FORM: &str = concat!(
        r#"{"name":"login","branch":"login","head":"c2","stack":["c2"],"former":["c0"],"files":{"#,
        r#""Cargo.lock":{"origin":null,"picked":false,"coverage":"Generated","since":2,"#,
        r#""pushed":null,"queued":null},"#,
        r#""a.rs":{"origin":null,"picked":false,"coverage":{"Known":{"base":"main","#,
        r#""ranges":{"0":2,"2":null},"rebased":["next",{"2":2,"4":null}]}},"since":2,"#,
        r#""pushed":null,"queued":{"at":2,"base":"main","lines_until":2}},"#,
        r#""b.bin":{"origin":null,"picked":false,"coverage":"Unknown","since":2,"#,
        r#""pushed":null,"queued":null}},"held":{"a.rs":["ahead"],"b.bin":["ahead"]}}"#,
    );
}
