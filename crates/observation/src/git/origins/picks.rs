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

fn log(root: &Path, format: &str) -> std::process::Command {
    let mut cmd = git(root);
    cmd.args([
        "--no-replace-objects",
        "log",
        "--no-show-signature",
        "--no-notes",
        "-z",
        format,
    ]);
    cmd
}

pub(super) fn verified(root: &Path, head: &str, scan: &Scan) -> Option<Origins> {
    let ids: BTreeSet<_> = scan.changes.values().map(|c| c.commit.as_str()).collect();
    if ids.is_empty() {
        return None;
    }
    let rows = graph::bounded(log(root, FORMAT).arg("--no-walk").args(&ids).arg("--"), "")?;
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
        log(root, FORMAT).args(["--no-merges", "-n256", "--branches", "--not", head, "--"]),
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

/// Cache only immutable commit evidence. The index and disk are still
/// compared against the local end of the landed prefix on every scan.
#[derive(Default)]
pub(in crate::git) struct Landing {
    head: String,
    tip: String,
    base: String,
    end: String,
    copies: Origins,
}

impl Landing {
    pub(in crate::git) fn resolve<'a>(
        &'a mut self,
        root: &Path,
        base: &str,
        head: &str,
        tip: &str,
    ) -> (&'a str, &'a Origins) {
        if self.head != head || self.tip != tip || self.base != base {
            *self = Self {
                head: head.into(),
                tip: tip.into(),
                base: base.into(),
                end: base.into(),
                copies: Origins::new(),
            };
            if head != base
                && tip != base
                && let Some((end, copies)) = landed_prefix(root, base, head, tip)
            {
                self.copies = copies;
                self.end = end;
            }
        }
        (&self.end, &self.copies)
    }
}

// A busy default branch can move hundreds of commits while a checkout
// sits idle. Locate possible starts by author time, which a rebase retains.
// Only read full metadata for the matching window, including every tie.
fn upstream_window(root: &Path, range: &str, topic: &[Commit<'_>]) -> Option<Vec<u8>> {
    let authored = topic.first()?.author[2];
    let times = graph::bounded(
        log(root, "--format=%at").args(["--first-parent", "-n16384", range, "--"]),
        "",
    )?;
    let mut starts = utf8(&times)
        .ok()?
        .split_terminator('\0')
        .enumerate()
        .filter_map(|(index, time)| (time == authored).then_some(index));
    // Git lists newest first. Include enough newer commits for the full
    // topic to follow any start, without assuming timestamps are ordered.
    let newest = starts.next()?;
    let oldest = starts.last().unwrap_or(newest);
    let skip = newest.saturating_sub(topic.len() - 1);
    let count = oldest - skip + 1;
    if count > 256 {
        return None;
    }
    graph::bounded(
        log(root, FORMAT).args([
            "--first-parent",
            &format!("--skip={skip}"),
            &format!("-n{count}"),
            range,
            "--",
        ]),
        "",
    )
}

fn landed_prefix(root: &Path, base: &str, head: &str, tip: &str) -> Option<(String, Origins)> {
    let local = graph::bounded(
        log(root, FORMAT).args(["--first-parent", "-n129", &format!("{base}..{head}"), "--"]),
        "",
    )?;
    let mut topic = commits(&local)?;
    if topic.len() >= 129 {
        return None; // The beginning of the branch may be missing.
    }
    topic.reverse();
    let upstream = upstream_window(root, &format!("{base}..{tip}"), &topic)?;
    let main = commits(&upstream)?;
    let first = topic.first()?;
    let matches = |a: &Commit, b: &Commit| a.author == b.author && a.message == b.message;
    let mut starts = main.iter().enumerate().filter(|(_, c)| matches(first, c));
    let (start, _) = starts.next()?;
    if starts.next().is_some() {
        return None;
    }
    // A rebase preserves author, date and message. Require an unbroken
    // sequence of exact parent-to-child changes too, never just patch IDs.
    let pairs = topic
        .iter()
        .zip(main[..=start].iter().rev())
        .take_while(|(a, b)| matches(a, b))
        .map(|(a, b)| (a.id, b.id))
        .collect();
    let mut copies = graph::equivalent(root, &pairs)?;
    let count = topic
        .iter()
        .take_while(|c| copies.contains_key(c.id))
        .count();
    let end = topic.get(count.checked_sub(1)?)?;
    for c in &topic[count..] {
        copies.remove(c.id);
    }
    Some((end.id.into(), copies))
}
