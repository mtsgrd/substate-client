//! What the crate's tests build snapshots from, so a field added to a
//! working set is given its default once.
use std::collections::BTreeMap;
use substate_protocol::{Lines, ReportId, WorkingSet};

pub(crate) fn lines(start: u32, end: u32) -> Lines {
    Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    }
}

/// A report of these files on a base, unpushed, with nothing else known.
pub(crate) fn working_set(
    report: &str,
    base: &str,
    files: BTreeMap<String, Option<Vec<Lines>>>,
) -> WorkingSet {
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
        report: ReportId(report.into()),
        base: base.into(),
        files,
    }
}
