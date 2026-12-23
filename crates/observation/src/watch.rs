use crate::{
    Fingerprints, Observer,
    git::{Checkout, Comparison, Moved},
};
use notify::event::{AccessKind, AccessMode};
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::Duration;
use substate_protocol::WorkingSet;

#[cfg(unix)]
mod live;
#[cfg(unix)]
pub use live::LiveObserver;

#[cfg(test)]
mod tests;

/// Lets the rest of a burst of writes arrive before a scan.
const SETTLE: Duration = Duration::from_millis(50);
/// Scans in a row that Git may cross before it counts as an error, as in a
/// long rebase.
const CROSSED: u32 = 5;

/// Observe a single checkout, including a linked worktree. Keep this alive
/// across client waits. The first call to next_snapshot reads immediately.
pub struct GitObserver {
    _watcher: RecommendedWatcher,
    scan: Scan,
}

// Both the blocking observer and the daemon worker use this same state.
// Dropping all event senders ends a blocked scan without a polling timer.
struct Scan {
    checkout: Checkout,
    comparison: Comparison,
    include_untracked: bool,
    changes: Changes,
    scan_pending: bool,
    last: Option<WorkingSet>,
}

impl GitObserver {
    /// Follow the selected remote's locally recorded HEAD. With multiple
    /// remotes, select one with `git config --local substate.remote <name>`.
    /// For an explicit comparison branch use [Self::new].
    pub fn from_remote_default(dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::open(dir.as_ref(), Comparison::Remote).map(|(observer, _)| observer)
    }

    /// Pass the repository's chosen default branch (e.g. "main" or
    /// "refs/remotes/origin/main"). Resolve it again on every scan.
    pub fn new(dir: impl AsRef<Path>, default_branch: impl Into<String>) -> io::Result<Self> {
        Self::open(dir.as_ref(), Comparison::Explicit(default_branch.into()))
            .map(|(observer, _)| observer)
    }

    fn open(dir: &Path, comparison: Comparison) -> io::Result<(Self, Trigger)> {
        let checkout = Checkout::discover(dir)?;
        comparison.check(&checkout.root)?;
        let (trigger, changes) = change_channel();
        let handler = trigger.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event| handler.event(event),
            Config::default().with_follow_symlinks(false),
        )
        .map_err(watch_error)?;

        // Watch directories before the initial read. This also catches
        // replacement by rename (editors, Git's index and packed refs).
        watcher
            .watch(&checkout.root, RecursiveMode::Recursive)
            .map_err(watch_error)?;
        if !checkout.common_dir.starts_with(&checkout.root) {
            watcher
                .watch(&checkout.common_dir, RecursiveMode::Recursive)
                .map_err(watch_error)?;
        }
        if !checkout.git_dir.starts_with(&checkout.common_dir)
            && !checkout.git_dir.starts_with(&checkout.root)
        {
            watcher
                .watch(&checkout.git_dir, RecursiveMode::NonRecursive)
                .map_err(watch_error)?;
        }

        let scan = Scan {
            checkout,
            comparison,
            include_untracked: false,
            changes,
            scan_pending: true,
            last: None,
        };
        Ok((
            Self {
                _watcher: watcher,
                scan,
            },
            trigger,
        ))
    }

    /// Untracked paths are private by default. Git's standard excludes
    /// still apply when the caller opts in.
    pub fn include_untracked(mut self, include: bool) -> Self {
        self.scan.include_untracked = include;
        self.scan.scan_pending = true;
        self
    }

    /// Reconcile after reconnecting, even if no filesystem event arrived.
    /// Returns the full current report, reusing its ID if nothing changed.
    pub fn rescan(&mut self) -> io::Result<WorkingSet> {
        self.scan.refresh(false, None)?;
        Ok(self.scan.last.clone().unwrap())
    }
}

impl Observer for GitObserver {
    type Error = io::Error;

    fn next_snapshot(&mut self) -> io::Result<Option<WorkingSet>> {
        Ok(self.scan.next(None)?.map(|(work, _)| work))
    }
}

impl Scan {
    fn refresh(
        &mut self,
        force: bool,
        fingerprints: Option<&mut Fingerprints>,
    ) -> io::Result<bool> {
        // A transient Git error must leave the last report intact and
        // allow a retry without waiting for another file change.
        self.scan_pending = true;
        let mut next = fingerprints.as_deref().map(Fingerprints::fresh);
        let work =
            self.checkout
                .snapshot(&self.comparison, self.include_untracked, next.as_mut())?;
        self.scan_pending = false;
        // Conflicts being resolved say nothing about the change itself:
        // the session keeps its last report until they are resolved.
        if self.checkout.resolving && self.last.is_some() {
            return Ok(false);
        }
        // Publish evidence only when the entire snapshot succeeded.
        let edited = fingerprints
            .zip(next)
            .is_some_and(|(old, new)| old.replace(new));
        // Unchanged but for the ID each snapshot draws anew.
        let unchanged = |last: &WorkingSet| {
            WorkingSet {
                report: last.report.clone(),
                ..work.clone()
            } == *last
        };
        if !force && !edited && self.last.as_ref().is_some_and(unchanged) {
            return Ok(false);
        }
        self.last = Some(work);
        Ok(true)
    }

    fn next(
        &mut self,
        mut fingerprints: Option<&mut Fingerprints>,
    ) -> io::Result<Option<(WorkingSet, bool)>> {
        let mut crossed = 0;
        loop {
            if !self.scan_pending {
                if self.changes.rx.recv().is_err() {
                    return Ok(None);
                }
                // A fixed window bounds latency even if writes never stop.
                std::thread::sleep(SETTLE);
                let _ = self.changes.rx.try_recv();
            }
            let recovery = self.changes.gap.swap(false, Ordering::AcqRel);
            match self.refresh(recovery, fingerprints.as_deref_mut()) {
                Ok(true) => return Ok(self.last.clone().map(|work| (work, recovery))),
                Ok(false) => crossed = 0,
                // Nothing was missed: the next scan sees what a later start
                // would have, so an ordinary commit is no gap.
                Err(error)
                    if crossed < CROSSED && error.get_ref().is_some_and(|e| e.is::<Moved>()) =>
                {
                    crossed += 1;
                    self.changes.gap.fetch_or(recovery, Ordering::AcqRel);
                    std::thread::sleep(SETTLE);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn watch_error(_: notify::Error) -> io::Error {
    io::Error::other("cannot watch Git checkout")
}

// Events are invalidations, never deltas. One pending scan covers every
// event up to its start. Retain the gap flag even if the channel is full.
#[derive(Clone)]
struct Trigger {
    tx: SyncSender<()>,
    gap: Arc<AtomicBool>,
}

struct Changes {
    rx: Receiver<()>,
    gap: Arc<AtomicBool>,
}

fn change_channel() -> (Trigger, Changes) {
    let (tx, rx) = mpsc::sync_channel(1);
    let gap = Arc::new(AtomicBool::new(false));
    (
        Trigger {
            tx,
            gap: gap.clone(),
        },
        Changes { rx, gap },
    )
}

impl Trigger {
    fn signal(&self, gap: bool) -> io::Result<()> {
        if gap {
            self.gap.store(true, Ordering::Release);
        }
        match self.tx.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => Ok(()),
            Err(TrySendError::Disconnected(())) => Err(io::Error::other("observer closed")),
        }
    }

    fn event(&self, event: notify::Result<Event>) {
        let gap = match event {
            Err(_) => true,
            Ok(event) if event.need_rescan() => true,
            // Git reads must not trigger another scan.
            Ok(event) => match event.kind {
                EventKind::Access(access) if access != AccessKind::Close(AccessMode::Write) => {
                    return;
                }
                _ => false,
            },
        };
        let _ = self.signal(gap);
    }
}
