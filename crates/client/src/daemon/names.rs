//! Tells sessions of names one of them removed and another still uses, as
//! `substate_observation::NameCheck` finds them. It reads Git on a thread
//! of its own, when a worktree changed or a listener came, and what it
//! finds stays on this computer: the service never hears of it.
use crate::{live::Live, state::State};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;
use substate_client::output::{self, RemovedNames};
use substate_observation::{Clash, NameCheck, Other, Worktree};
use substate_protocol::SessionId;

struct Job {
    worktrees: Vec<Worktree>,
    changed: BTreeSet<PathBuf>,
}

pub(super) struct Names {
    jobs: Option<mpsc::Sender<Job>>,
    results: mpsc::Receiver<BTreeSet<Clash>>,
    found: BTreeSet<Clash>,
    /// What each session's listener has printed. A clash is said once: one
    /// more branch using the name is another.
    told: BTreeMap<SessionId, BTreeSet<Clash>>,
    /// A listener came, which may be the first to look since a fetch.
    pub asked: bool,
}

impl Names {
    /// `waker` ends the daemon's wait once there is a result.
    pub fn new(waker: Arc<UnixStream>) -> Self {
        let (jobs, work) = mpsc::channel::<Job>();
        let (done, results) = mpsc::channel();
        let started = thread::Builder::new()
            .name("substate-names".into())
            .spawn(move || {
                let mut check = NameCheck::default();
                while let Ok(mut job) = work.recv() {
                    // Edits come in bursts: only the latest state matters.
                    while let Ok(next) = work.try_recv() {
                        let changed = std::mem::replace(&mut job, next).changed;
                        job.changed.extend(changed);
                    }
                    if done
                        .send(check.clashes(&job.worktrees, &job.changed))
                        .is_err()
                    {
                        return;
                    }
                    let _ = (&*waker).write(&[1]);
                }
            });
        Self {
            jobs: started.is_ok().then_some(jobs),
            results,
            found: BTreeSet::new(),
            told: BTreeMap::new(),
            asked: false,
        }
    }

    /// Ask for a check when something moved, and take what the last found.
    /// True when that changed, so waiting listeners look again.
    pub fn tick(&mut self, live: &Live, state: &State) -> bool {
        self.told.retain(|id, _| state.sessions.contains_key(id));
        let (worktrees, mut changed) = live.worktrees();
        if std::mem::take(&mut self.asked) {
            changed.extend(worktrees.iter().map(|w| w.root.clone()));
        }
        if !changed.is_empty()
            && let Some(jobs) = &self.jobs
        {
            let _ = jobs.send(Job { worktrees, changed });
        }
        match self.results.try_iter().last() {
            Some(found) if found != self.found => {
                self.found = found;
                true
            }
            _ => false,
        }
    }

    /// What session `id` at `root` has not been told.
    pub fn news(&self, id: &SessionId, root: &std::path::Path) -> BTreeSet<Clash> {
        let told = self.told.get(id);
        self.found
            .iter()
            .filter(|c| c.root == root && told.is_none_or(|told| !told.contains(*c)))
            .cloned()
            .collect()
    }

    pub fn printed(&mut self, id: &SessionId, news: BTreeSet<Clash>) {
        if !news.is_empty() {
            self.told.entry(id.clone()).or_default().extend(news);
        }
    }
}

/// The news in words. Names that go with the same others share a line.
pub(super) fn said(news: &BTreeSet<Clash>, live: &Live, state: &State) -> String {
    let mut by_name = BTreeMap::<(bool, &str), BTreeSet<String>>::new();
    for clash in news {
        let other = match &clash.other {
            Other::Branch(name) => output::work(Some(name), None),
            Other::Worktree(root) => {
                let session = state
                    .sessions
                    .iter()
                    .find(|(_, s)| s.binding.as_ref().is_some_and(|b| &b.root == root));
                output::work(live.branch(root), session.map(|(id, _)| id.0.as_str()))
            }
        };
        let key = (clash.removes, clash.name.as_str());
        by_name.entry(key).or_default().insert(other);
    }
    let mut lines = BTreeMap::<(bool, BTreeSet<String>), Vec<&str>>::new();
    for ((removes, name), others) in by_name {
        lines.entry((removes, others)).or_default().push(name);
    }
    let lines: Vec<_> = lines
        .into_iter()
        .map(|((removes, others), names)| RemovedNames {
            removes,
            names,
            others: others.into_iter().collect(),
        })
        .collect();
    output::removed_names(&lines)
}
