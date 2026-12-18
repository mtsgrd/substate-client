use super::{Comparison, GitObserver, Scan, Trigger};
use crate::Fingerprints;
use notify::RecommendedWatcher;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use substate_protocol::{RepositoryId, WorkingSet};

type Update = io::Result<(WorkingSet, bool, Fingerprints)>;

/// A local, opt-in observation for the Unix daemon. Register this descriptor
/// for readability alongside the daemon sockets. Only poll() consumes it.
/// Git runs on a worker; no periodic timeout is needed while idle.
pub struct LiveObserver {
    root: PathBuf,
    repository: RepositoryId,
    _watcher: RecommendedWatcher,
    trigger: Trigger,
    ready: UnixStream,
    updates: Receiver<Update>,
    recovered: bool,
    fingerprints: Fingerprints,
}

impl LiveObserver {
    /// Start observation, including the initial scan. Without an override,
    /// follow the selected remote's HEAD, or local main for a repository
    /// with no remotes. Multiple remotes require local `substate.remote`.
    pub fn new(
        dir: impl AsRef<Path>,
        base: Option<&str>,
        include_untracked: bool,
    ) -> io::Result<Self> {
        let dir = dir.as_ref();
        let comparison = match base {
            Some(name) => Comparison::Explicit(name.to_owned()),
            None => Comparison::Automatic,
        };
        let (observer, trigger) = GitObserver::open(dir, comparison)?;
        let GitObserver { _watcher, scan } = observer.include_untracked(include_untracked);
        let root = scan.checkout.root.clone();
        let repository = scan.checkout.local_repository()?;
        let (ready, notify) = UnixStream::pair()?;
        ready.set_nonblocking(true)?;
        let (tx, updates) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("substate-observe".into())
            .spawn(move || run(scan, tx, notify))?;
        Ok(Self {
            root,
            repository,
            _watcher,
            trigger,
            ready,
            updates,
            recovered: false,
            fingerprints: Fingerprints::default(),
        })
    }

    /// Local checkout path for deduplicating watches, never for diagnostics.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Local-only scope shared by linked worktrees, not an authenticated ID.
    pub fn repository(&self) -> &RepositoryId {
        &self.repository
    }

    /// Return one ready report or error, or None immediately when idle.
    pub fn poll(&mut self) -> io::Result<Option<WorkingSet>> {
        match self.ready.read(&mut [0]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
            Ok(0) => return Err(io::Error::other("observer closed")),
            Ok(_) => {}
        }
        let (work, recovered, fingerprints) = self
            .updates
            .try_recv()
            .map_err(|_| io::Error::other("missing observation"))??;
        self.recovered = recovered;
        self.fingerprints = fingerprints;
        Ok(Some(work))
    }

    /// Local evidence for the last report returned by poll(). Discard prior
    /// comparisons across errors, recovery gaps and observer restarts.
    pub fn fingerprints(&self) -> &Fingerprints {
        &self.fingerprints
    }

    /// True if the last delivered report followed a gap or requested rescan.
    pub fn last_was_recovery(&self) -> bool {
        self.recovered
    }

    /// Queue a full report on reconnect, even for an unchanged worktree.
    pub fn request_rescan(&self) -> io::Result<()> {
        self.trigger.signal(true)
    }
}

impl AsFd for LiveObserver {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.ready.as_fd()
    }
}

// One byte per queued result keeps readiness and data paired. A slow
// consumer bounds the worker here while filesystem events still coalesce.
// Dropping LiveObserver closes both channels and releases an idle worker.
fn run(mut scan: Scan, tx: SyncSender<Update>, mut notify: UnixStream) {
    let mut fingerprints = Fingerprints::default();
    loop {
        let update = match scan.next(Some(&mut fingerprints)) {
            Ok(Some((work, recovery))) => Ok((work, recovery, fingerprints.clone())),
            Ok(None) => break,
            Err(error) => {
                // Wait for a new event or explicit retry. A broken checkout
                // must never cause a busy loop or send an empty working set.
                scan.scan_pending = false;
                scan.changes
                    .gap
                    .store(true, std::sync::atomic::Ordering::Release);
                Err(error)
            }
        };
        if tx.send(update).is_err() || notify.write_all(&[1]).is_err() {
            break;
        }
    }
}
