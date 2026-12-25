//! What a session reports of its work.
use crate::Spans;
use std::collections::BTreeMap;
use substate_protocol::{Lines, Rebased, ReportId, WorkingSet, github::GitContext};

/// The file a test edits when which one doesn't matter.
pub const FILE: &str = "src/lib.rs";

/// A report on `main` of no files, unpushed, with nothing else known.
#[must_use]
pub fn work() -> WorkingSet {
    WorkingSet {
        repository_name: None,
        task_title: None,
        session_name: None,
        doing: None,
        tool: None,
        tool_session: None,
        insertions: BTreeMap::new(),
        git: None,
        origins: BTreeMap::new(),
        cherry_picks: BTreeMap::new(),
        bases: BTreeMap::new(),
        rebased: BTreeMap::new(),
        landed: None,
        pushed: false,
        branch: None,
        default_branch: None,
        commits: Vec::new(),
        checkout: None,
        report: ReportId("report".into()),
        base: "main".into(),
        files: BTreeMap::new(),
    }
}

/// Edits to `FILE` on a branch not pushed yet.
pub fn editing(spans: impl Spans) -> WorkingSet {
    work().and(FILE, spans)
}

/// Edits to `FILE` on a pushed branch.
pub fn pushed(spans: impl Spans) -> WorkingSet {
    WorkingSet {
        pushed: true,
        ..editing(spans)
    }
}

/// The same lines of each path.
pub fn files(paths: &[&str], spans: impl Spans) -> BTreeMap<String, Option<Vec<Lines>>> {
    let spans = spans.spans();
    paths
        .iter()
        .map(|&path| (path.to_owned(), spans.clone()))
        .collect()
}

/// More of what a report says. What is about files is said of each that the
/// report has by then.
#[must_use]
pub trait Work {
    /// It edits this path too.
    fn and(self, path: &str, spans: impl Spans) -> Self;
    /// The commit it is compared with.
    fn on(self, base: &str) -> Self;
    /// The commit that last changed its files as of its base.
    fn since(self, digit: char) -> Self;
    /// The same edits on the newer contents that this commit gave its files.
    fn rebased(self, digit: char, spans: impl Spans) -> Self;
    /// Its files are clean, last changed by this commit.
    fn committed(self, digit: char) -> Self;
    /// The branch's commits beyond the base, newest first.
    fn holding(self, digits: &str) -> Self;
    fn branch(self, name: &str) -> Self;
    /// The name the session was started with.
    fn named(self, name: &str) -> Self;
    /// The checkout it shares with others that name the same one.
    fn checkout(self, digit: char) -> Self;
    /// GitHub knows its repository, and its branch at this head.
    fn at(self, branch: &str, head: &str) -> Self;
}

impl Work for WorkingSet {
    fn and(mut self, path: &str, spans: impl Spans) -> Self {
        self.files.insert(path.into(), spans.spans());
        self
    }

    fn on(self, base: &str) -> Self {
        Self {
            base: base.into(),
            ..self
        }
    }

    fn since(mut self, digit: char) -> Self {
        self.bases = each(&self, crate::sha(digit));
        self
    }

    fn rebased(mut self, digit: char, spans: impl Spans) -> Self {
        let rebased = Rebased {
            base: crate::sha(digit),
            lines: spans.spans().expect("known lines"),
        };
        self.rebased = each(&self, rebased);
        self
    }

    fn committed(mut self, digit: char) -> Self {
        self.origins = each(&self, crate::sha(digit));
        self
    }

    fn holding(self, digits: &str) -> Self {
        Self {
            commits: digits.chars().map(crate::sha).collect(),
            ..self
        }
    }

    fn branch(self, name: &str) -> Self {
        Self {
            branch: Some(name.into()),
            ..self
        }
    }

    fn named(self, name: &str) -> Self {
        Self {
            session_name: Some(name.into()),
            ..self
        }
    }

    fn checkout(self, digit: char) -> Self {
        Self {
            checkout: Some(digit.to_string().repeat(32)),
            ..self
        }
    }

    fn at(self, branch: &str, head: &str) -> Self {
        let git = GitContext {
            slug: crate::github::SLUG.into(),
            branch: Some(branch.into()),
            head: head.into(),
            upstream_head: None,
        };
        Self {
            git: Some(git),
            ..self
        }
    }
}

fn each<T: Clone>(work: &WorkingSet, value: T) -> BTreeMap<String, T> {
    work.files
        .keys()
        .map(|path| (path.clone(), value.clone()))
        .collect()
}
