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
    use substate_protocol::{ReportId, Signal, WorkingSet};
    use substate_testkit::{Unknown, Work, id, lines, sha, work};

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
            sha(['a', 'b', 'c', 'd'][self.roll(4) as usize])
        }

        fn session(&mut self) -> SessionId {
            id(["a", "b", "c", "d"][self.roll(4) as usize])
        }

        fn work(&mut self, position: u64) -> WorkingSet {
            let mut work = WorkingSet {
                report: ReportId(position.to_string()),
                ..work()
            };
            for path in ["one.rs", "two.rs", "Cargo.lock"] {
                if self.roll(3) == 0 {
                    continue;
                }
                let start = self.roll(20) as u32 + 1;
                let known = self.roll(5) > 0;
                let ranges = known.then(|| vec![lines(start..=start + self.roll(10) as u32)]);
                work.files.insert(path.into(), ranges);
                if self.roll(3) == 0 {
                    work.origins.insert(path.into(), self.commit());
                }
                if known && self.roll(3) == 0 {
                    let moved = substate_protocol::Rebased {
                        base: self.commit(),
                        lines: vec![lines(start + 2..=start + 4)],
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

    /// One step for a coordinator: a session's report, or its end.
    fn step(
        coordinator: &mut Coordinator,
        session: &SessionId,
        position: u64,
        work: Option<&WorkingSet>,
    ) -> Vec<(SessionId, Signal)> {
        match work {
            Some(work) => coordinator.apply(session, position, work.clone()),
            None => coordinator.expire(session, position, ReportId(position.to_string())),
        }
    }

    // Journey: any order of steps must come out the same, so it plays 60 random ones in full.
    #[test]
    fn a_coordinator_reloaded_after_every_change_decides_as_one_never_stopped() {
        let mut told = 0;
        for seed in 1..=60 {
            let mut dice = Dice(seed * 7919);
            let [mut kept, mut reloaded] = [Coordinator::default(), Coordinator::default()];
            for position in 1..=80 {
                let session = dice.session();
                let work = (dice.roll(6) > 0).then(|| dice.work(position));
                let was = step(&mut kept, &session, position, work.as_ref());
                let now = step(&mut reloaded, &session, position, work.as_ref());
                assert_eq!(was, now, "seed {seed}, position {position}");
                told += was.len();
                let rows = reloaded.saved().unwrap();
                assert_eq!(rows, kept.saved().unwrap());
                // The server leaves a repeated report out: it would change nothing.
                if work.is_some() {
                    let mut again = kept.clone();
                    let repeated = step(&mut again, &session, position + 1, work.as_ref());
                    assert_eq!((repeated, again.saved().unwrap()), (vec![], rows.clone()));
                }
                reloaded = Coordinator::restore(&rows).unwrap();
            }
        }
        // Enough happened for the comparison to mean something.
        assert!(told > 5_000, "{told}");
    }

    /// `behind` waits for `ahead` in files of each kind, and has since
    /// dropped a commit: a row with something in every field.
    fn every_field() -> Coordinator {
        let rebased = substate_protocol::Rebased {
            base: "next".into(),
            lines: vec![lines(3..=4)],
        };
        let holding = |commit: &str| WorkingSet {
            commits: vec![commit.into()],
            rebased: [("a.rs".into(), rebased.clone())].into(),
            ..work()
                .and("a.rs", 1..=2)
                .and("b.bin", Unknown)
                .and("Cargo.lock", Unknown)
                .branch("login")
                .named("Login")
        };
        let ahead = WorkingSet {
            pushed: true,
            origins: [("a.rs".into(), "c1".into())].into(),
            ..holding("c1")
        };
        let mut coordinator = Coordinator::default();
        coordinator.apply(&id("ahead"), 1, ahead);
        coordinator.apply(&id("behind"), 2, holding("c0"));
        coordinator.apply(&id("behind"), 3, holding("c2"));
        coordinator
    }

    /// If this fails, rows already saved no longer read, or read as something else: raise
    /// [`VERSION`] with it.
    #[test]
    fn a_saved_row_keeps_its_form() {
        assert_eq!(every_field().saved().unwrap()["behind"], FORM);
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
