//! Candidate discovery stays local. Only exact tree comparisons prove a copy.
use super::{Origins, Scan, git, graph, utf8};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const FORMAT: &str = "--format=%H%x00%ct%x00%an%x00%ae%x00%at%x00%B";

#[derive(PartialEq, Eq)]
struct Commit<'a> {
    id: &'a str,
    time: u64,
    author: [&'a str; 3],
    message: &'a str,
}

fn commits(rows: &[u8]) -> Option<Vec<Commit<'_>>> {
    let mut fields = utf8(rows).ok()?.split_terminator('\0');
    let mut result = Vec::new();
    while let Some(id) = fields.next() {
        result.push(Commit {
            id,
            time: fields.next()?.parse().ok()?,
            author: [fields.next()?, fields.next()?, fields.next()?],
            message: fields.next()?,
        });
    }
    Some(result)
}

fn log(root: &Path) -> std::process::Command {
    let mut cmd = git(root);
    cmd.args([
        "--no-replace-objects",
        "log",
        "--no-show-signature",
        "--no-notes",
        "-z",
        FORMAT,
    ]);
    cmd
}

pub(super) fn verified(root: &Path, head: &str, scan: &Scan) -> Option<Origins> {
    let ids: BTreeSet<_> = scan.changes.values().map(|c| c.commit.as_str()).collect();
    if ids.is_empty() {
        return None;
    }
    let rows = graph::bounded(log(root).arg("--no-walk").args(&ids).arg("--"), "")?;
    let changes = commits(&rows)?;
    let mut pairs = BTreeMap::new();
    let mut ordinary = Vec::new();
    for change in changes {
        if !ids.contains(change.id) {
            continue;
        }
        if let Some(source) = trailer(change.message) {
            if source.len() == change.id.len() && source.bytes().all(|b| b.is_ascii_hexdigit()) {
                pairs.insert(change.id, source);
            }
        } else {
            ordinary.push(change);
        }
    }
    let candidates = discover(root, head, &ordinary).unwrap_or_default();
    for (picked, source) in &candidates {
        pairs.insert(picked, source);
    }
    graph::equivalent(root, &pairs)
}

// Require a recorded cherry-pick in this checkout. Matching independently
// authored commits, even byte-for-byte, must never be enough on their own.
fn discover(root: &Path, head: &str, changes: &[Commit<'_>]) -> Option<Origins> {
    if changes.is_empty() {
        return None;
    }
    let actions = graph::bounded(
        git(root).args([
            "--no-replace-objects",
            "reflog",
            "show",
            "-n128",
            "--format=%H %gs",
            "HEAD",
        ]),
        "",
    )?;
    let picked: BTreeSet<_> = utf8(&actions)
        .ok()?
        .lines()
        .filter_map(|row| row.split_once(" cherry-pick: ").map(|(id, _)| id))
        .collect();
    let mut copies = changes.iter().filter(|c| picked.contains(c.id)).peekable();
    copies.peek()?;
    let rows = graph::bounded(
        log(root).args(["--no-merges", "-n256", "--branches", "--not", head, "--"]),
        "",
    )?;
    let sources = commits(&rows)?;
    let mut candidates = Origins::new();
    for copy in copies {
        let mut matches = sources.iter().filter(|c| {
            c.time <= copy.time && c.author == copy.author && c.message == copy.message
        });
        if let Some(source) = matches.next()
            && matches.next().is_none()
        {
            candidates.insert(copy.id.into(), source.id.into());
        }
    }
    Some(candidates)
}

fn trailer(message: &str) -> Option<&str> {
    message
        .trim_end()
        .lines()
        .last()?
        .strip_prefix("(cherry picked from commit ")?
        .strip_suffix(')')
}
