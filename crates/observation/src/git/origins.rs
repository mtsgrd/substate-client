//! Attribute clean paths only when their history identifies a unique commit.
//! Index object IDs check local cleanliness. Only commit IDs enter a report.
mod graph;
mod picks;
pub(super) use picks::Landing;

use super::{Files, utf8};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::Command;

type Origins = BTreeMap<String, String>;

/// Git for history evidence, which only the objects as stored can give: a
/// replace ref could make one commit stand in for another.
fn git(root: &Path) -> Command {
    let mut cmd = super::git(root);
    cmd.arg("--no-replace-objects");
    cmd
}

#[derive(Default)]
pub(super) struct History {
    head: String,
    base: String,
    scan: Scan,
    picks: Origins,
}

#[derive(Default)]
struct Scan {
    /// Paths whose current entry comes from one commit.
    changes: BTreeMap<String, Change>,
    /// Every path that any scanned commit touched.
    touched: BTreeSet<String>,
    /// False if commits were left out, so an untouched path proves nothing.
    complete: bool,
    /// The commits scanned, newest first.
    commits: Vec<String>,
}

/// What a reported path has instead of contents. A path in neither set has
/// a history that names no single commit, or could not be read.
#[derive(Default)]
pub(super) struct Evidence {
    pub origins: Origins,
    pub cherry_picks: Origins,
    /// Local only. Edits that no commit holds yet.
    pub dirty: BTreeSet<String>,
    /// The branch's commits beyond its base, newest first.
    pub commits: Vec<String>,
}

struct Change {
    commit: String,
    mode: String,
    object: String,
}

impl History {
    pub(super) fn clean(&mut self, root: &Path, base: &str, head: &str, files: &Files) -> Evidence {
        if files.is_empty() || head == base {
            return Evidence {
                dirty: files.keys().cloned().collect(),
                ..Evidence::default()
            };
        }
        // Reuse immutable history across editor events. Always check both
        // the index and disk again, including when only the index changed.
        if self.head != head || self.base != base {
            let Some(scan) = graph::history(root, base, head) else {
                return Evidence::default();
            };
            *self = Self {
                head: head.into(),
                base: base.into(),
                picks: picks::verified(root, head, &scan).unwrap_or_default(),
                scan,
            };
        }
        let candidates = files
            .keys()
            .filter_map(|path| {
                self.scan
                    .changes
                    .get(path)
                    .map(|change| (path.as_str(), change))
            })
            .collect();
        let Some(origins) = clean_paths(root, candidates) else {
            return Evidence::default();
        };
        let scan = &self.scan;
        let dirty = files
            .keys()
            .filter(|&path| !origins.contains_key(path))
            .filter(|&path| {
                scan.changes.contains_key(path) || (scan.complete && !scan.touched.contains(path))
            })
            .cloned()
            .collect();
        let cherry_picks = origins
            .values()
            .filter_map(|id| Some((id.clone(), self.picks.get(id)?.clone())))
            .collect();
        Evidence {
            origins,
            dirty,
            cherry_picks,
            commits: self.scan.commits.clone(),
        }
    }
}

fn clean_paths(root: &Path, mut paths: BTreeMap<&str, &Change>) -> Option<Origins> {
    let mut origins = Origins::new();
    if paths.is_empty() {
        return Some(origins);
    }
    let output = git(root)
        .args([
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "-v",
            "--stage",
            "--cached",
            "--modified",
            "--",
        ])
        .args(paths.keys())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // H marks a normal tracked entry. A dirty file has a second C row;
    // conflicts, skip-worktree and assume-unchanged also disqualify it.
    for row in utf8(&output.stdout).ok()?.split_terminator('\0') {
        let (info, path) = row.split_once('\t')?;
        let Some(change) = paths.get(path) else {
            continue;
        };
        let mut values = info.split_ascii_whitespace();
        if values.next()? == "H"
            && matches!(change.mode.as_str(), "100644" | "100755" | "120000")
            && values.next()? == change.mode
            && values.next()? == change.object
            && values.next()? == "0"
        {
            origins.insert(path.to_owned(), change.commit.clone());
        } else {
            paths.remove(path);
            origins.remove(path);
        }
    }
    // A staged replacement has already disqualified the deletion. Check
    // the disk against proven live entries before adding any deletions.
    let removed: Vec<_> = paths
        .into_iter()
        .filter(|(path, change)| change.mode == "000000" && deleted(root, path, &origins))
        .map(|(path, change)| (path.to_owned(), change.commit.clone()))
        .collect();
    origins.extend(removed);
    Some(origins)
}

fn deleted(root: &Path, path: &str, clean: &Origins) -> bool {
    // Walk only as far as the first missing component or leaf. Never
    // follow a replacement symlink. A clean file can replace a directory
    // containing this path, but an untracked or dirty one proves nothing.
    let parents = path.match_indices('/').map(|(end, _)| &path[..end]);
    for part in parents.chain(std::iter::once(path)) {
        match root.join(part).symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return part != path && clean.contains_key(part),
            Err(error) => return error.kind() == io::ErrorKind::NotFound,
        }
    }

    // A directory replaced a file. Require a proven descendant so an
    // unrelated untracked directory cannot stand in for committed work.
    let prefix = format!("{path}/");
    clean
        .range(prefix.clone()..)
        .next()
        .is_some_and(|(child, _)| child.starts_with(&prefix))
}
