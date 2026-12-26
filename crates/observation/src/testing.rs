//! What the crate's tests share: a repository with two checkouts, what is
//! done in one, the watch on it and what a report is compared with.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use substate_protocol::{Lines, WorkingSet};

pub use crate::worktrees::{FILE, ORIGINAL, Repo, git};
use crate::{GitObserver, Observer};

/// A checkout and what a person does in it. A `Repo` stands for its linked
/// one, on `topic`; `repo.main` is the other, on `main`.
pub trait Checkout {
    fn root(&self) -> &Path;

    /// Run Git commands, one to a line and with no spaces in their words.
    /// Returns what the last one says.
    fn git(&self, commands: &str) -> String {
        let run = |line: &str| git(self.root(), &line.split_whitespace().collect::<Vec<_>>());
        commands.lines().map(run).last().unwrap()
    }

    fn head(&self) -> String {
        self.git("rev-parse HEAD")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn delete(&self, path: &str) {
        fs::remove_file(self.root().join(path)).unwrap();
    }

    fn stage(&self, path: &str, text: &str) {
        self.write(path, text);
        git(self.root(), &["add", "--", path]);
    }

    /// Commit every tracked edit. Returns the commit, as `save` does.
    fn commit(&self, message: &str) -> String {
        git(self.root(), &["commit", "-qam", message]);
        self.head()
    }

    /// Commit an edit under a message no other commit has.
    fn save(&self, path: &str, text: &str) -> String {
        static EDITS: AtomicU32 = AtomicU32::new(1);
        self.stage(path, text);
        self.commit(&format!("edit {}", EDITS.fetch_add(1, Ordering::Relaxed)))
    }

    /// Commit an edit on a new branch from main.
    fn side(&self, branch: &str, path: &str, text: &str) -> String {
        self.git(&format!("switch -qc {branch} main"));
        self.save(path, text)
    }

    /// Merge branches into topic, always as a commit of its own.
    fn join(&self, branches: &str) -> String {
        self.git(&format!(
            "switch -q topic\nmerge --no-ff -m join {branches}"
        ));
        self.head()
    }

    /// Another checkout beside this one, on a new branch from here.
    fn worktree(&self, name: &str) -> PathBuf {
        let path = self.root().with_file_name(name);
        self.git(&format!("worktree add -b {name} ../{name}"));
        path
    }

    /// Add a remote whose default branch is at `tip`.
    fn remote(&self, name: &str, url: &str, default: &str, tip: &str) {
        self.git(&format!("remote add {name} {url}"));
        self.fetched(&format!("{name}/{default}"), tip);
        self.git(&format!("remote set-head {name} {default}"));
    }

    /// Move a remote's branch, as a fetch does.
    fn fetched(&self, branch: &str, tip: &str) {
        self.git(&format!("update-ref refs/remotes/{branch} {tip}"));
    }

    fn watch(&self) -> Watch {
        Watch::on(GitObserver::new(self.root(), "main"))
    }

    /// What a new watch reports first.
    fn scan(&self) -> WorkingSet {
        self.watch().scan()
    }

    /// A watch that has given its first report.
    fn watching(&self) -> (Watch, WorkingSet) {
        self.watch().started()
    }

    /// The same, comparing with the remote's default branch.
    fn following(&self) -> (Watch, WorkingSet) {
        Watch::on(GitObserver::from_remote_default(self.root())).started()
    }
}

impl Checkout for Path {
    fn root(&self) -> &Path {
        self
    }
}

impl Checkout for Repo {
    fn root(&self) -> &Path {
        &self.linked
    }
}

/// An observer whose waits end, so one that misses a change fails its test.
pub struct Watch(Option<GitObserver>);

impl Watch {
    pub fn on(observer: std::io::Result<GitObserver>) -> Self {
        Self(Some(observer.unwrap()))
    }

    fn started(mut self) -> (Self, WorkingSet) {
        let first = self.next();
        (self, first)
    }

    pub fn untracked(self) -> Self {
        Self(self.0.map(|observer| observer.include_untracked(true)))
    }

    pub fn observer(&mut self) -> &mut GitObserver {
        self.0.as_mut().unwrap()
    }

    /// The next report, once there is one.
    pub fn next(&mut self) -> WorkingSet {
        let mut observer = self.0.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let work = observer.next_snapshot().unwrap().unwrap();
            let _ = tx.send((observer, work));
        });
        let (observer, work) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        self.0 = Some(observer);
        work
    }

    /// The report as of now, without waiting for a change.
    pub fn scan(&mut self) -> WorkingSet {
        self.observer().rescan().unwrap()
    }
}

/// `ORIGINAL` with some of its words changed.
pub fn edited(changes: &[(&str, &str)]) -> String {
    changes
        .iter()
        .fold(ORIGINAL.into(), |text, (from, to)| text.replace(from, to))
}

pub fn lines(start: u32, end: u32) -> Lines {
    Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    }
}

/// Ranges as written, such as `2-3 7-8`.
pub fn ranges(text: &str) -> Vec<Lines> {
    let range = |range: &str| {
        let (start, end) = range.split_once('-').unwrap();
        lines(start.parse().unwrap(), end.parse().unwrap())
    };
    text.split_whitespace().map(range).collect()
}

/// A report's files by their ranges, with `?` for one that has none.
pub fn files<const N: usize>(files: [(&str, &str); N]) -> BTreeMap<String, Option<Vec<Lines>>> {
    let entry = |(path, text): (&str, &str)| (path.into(), (text != "?").then(|| ranges(text)));
    files.into_iter().map(entry).collect()
}

/// A report's insertions, by the same writing.
pub fn insertions<const N: usize>(files: [(&str, &str); N]) -> BTreeMap<String, Vec<Lines>> {
    let entry = |(path, text): (&str, &str)| (path.into(), ranges(text));
    files.into_iter().map(entry).collect()
}

/// Paths to commits, as a report's origins and bases are.
pub fn commits<const N: usize>(paths: [(&str, &str); N]) -> BTreeMap<String, String> {
    paths
        .map(|(path, commit)| (path.into(), commit.into()))
        .into()
}
