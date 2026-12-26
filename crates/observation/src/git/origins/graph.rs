//! A bounded commit graph with one explicit tree comparison per parent.
//! Missing edges, including history outside the window, are never proof.
use super::{Change, Scan, git, utf8};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

type Graph<'a> = BTreeMap<&'a str, Vec<Parent<'a>>>;

struct Parent<'a> {
    id: &'a str,
    changed: BTreeMap<&'a str, Entry<'a>>,
}

#[derive(PartialEq, Eq)]
struct Entry<'a> {
    raw: &'a str,
    old_mode: &'a str,
    old_object: &'a str,
    mode: &'a str,
    object: &'a str,
}

const COMMITS: usize = substate_protocol::MAX_COMMITS;

pub(super) fn history(root: &Path, base: &str, head: &str) -> Option<Scan> {
    let listed = git(root)
        .args([
            "rev-list",
            "--parents",
            &format!("--max-count={COMMITS}"),
            &format!("{base}..{head}"),
            "--",
        ])
        .output()
        .ok()
        .filter(|listed| listed.status.success())?;
    let commits = utf8(&listed.stdout).ok()?;
    // Ask Git for explicit pairs. A combined merge diff omits paths taken
    // unchanged from either side. An empty parent diff also matters.
    let mut edges = String::new();
    for line in commits.lines() {
        let mut ids = line.split_ascii_whitespace();
        let id = ids.next()?;
        for parent in ids {
            writeln!(edges, "{id} {parent}").ok()?;
        }
    }
    let raw = compare(root, &edges)?;
    let graph = parse(utf8(&raw).ok()?, &edges)?;
    let paths: BTreeSet<_> = graph
        .values()
        .flatten()
        .flat_map(|parent| parent.changed.keys().copied())
        .collect();
    Some(Scan {
        commits: commits
            .lines()
            .filter_map(|line| line.split_ascii_whitespace().next())
            .map(str::to_owned)
            .collect(),
        changes: paths
            .iter()
            .filter_map(|path| Some(((*path).to_owned(), resolve(&graph, head, path)?)))
            .collect(),
        touched: paths.iter().map(|path| (*path).to_owned()).collect(),
        complete: commits.lines().count() < COMMITS,
    })
}

/// Verify both sides of every changed entry, including mode and deletion.
/// A matching subject, patch-id or final file alone cannot prove a copy.
pub(super) fn equivalent(root: &Path, pairs: &BTreeMap<&str, &str>) -> Option<super::Origins> {
    let ids = pairs.iter().flat_map(|(&a, &b)| [a, b]).collect();
    let (edges, raw) = comparisons(root, ids)?;
    let graph = parse(utf8(&raw).ok()?, &edges)?;
    let mut verified = super::Origins::new();
    for (&picked, &source) in pairs {
        if let (Some([copy]), Some([original])) = (
            graph.get(picked).map(Vec::as_slice),
            graph.get(source).map(Vec::as_slice),
        ) && !copy.changed.is_empty()
            && copy.changed == original.changed
            && !pairs.contains_key(source)
        {
            verified.insert(picked.into(), source.into());
        }
    }
    Some(verified)
}

fn comparisons(root: &Path, ids: BTreeSet<&str>) -> Option<(String, Vec<u8>)> {
    if ids.is_empty() {
        return None;
    }
    let mut cmd = git(root);
    cmd.args(["rev-list", "--no-walk", "--parents"])
        .args(ids)
        .arg("--");
    let rows = bounded(&mut cmd, "")?;
    let edges: String = utf8(&rows)
        .ok()?
        .lines()
        .filter(|row| row.split_ascii_whitespace().count() == 2)
        .map(|row| format!("{row}\n"))
        .collect();
    let raw = compare(root, &edges)?;
    Some((edges, raw))
}

/// Advance through fully verified commits, then keep the verified paths
/// of the first partial commit. Never skip past unresolved local changes.
pub(super) fn landing(root: &Path, pairs: &[(&str, &str)]) -> Option<super::picks::Published> {
    let ids = pairs.iter().flat_map(|&(a, b)| [a, b]).collect();
    let (edges, raw) = comparisons(root, ids)?;
    let graph = parse(utf8(&raw).ok()?, &edges)?;
    let mut result = super::picks::Published::default();
    let mut budget = 32;
    for &(local, upstream) in pairs {
        let (Some([topic]), Some([main])) = (
            graph.get(local).map(Vec::as_slice),
            graph.get(upstream).map(Vec::as_slice),
        ) else {
            break;
        };
        let mut verified = BTreeSet::new();
        for (&path, change) in &topic.changed {
            let coordinate = match main.changed.get(path) {
                Some(other) if change == other => upstream,
                // A clean replay proves publication, but line numbers in
                // the local file may differ from the published version.
                Some(other) if replayed(root, change, other, &mut budget) => local,
                _ => continue,
            };
            verified.insert(path.to_owned());
            result.paths.insert(path.into(), coordinate.into());
        }
        if verified.len() != topic.changed.len() {
            if !verified.is_empty() {
                result.partial = Some((local.into(), verified));
            }
            break;
        }
        result.end = Some(local.into());
        result.landed = Some(upstream.into());
    }
    (!result.paths.is_empty()).then_some(result)
}

// Only ordinary text modifications with unchanged modes are eligible.
// The replay leaves the checkout alone. Conflicts, large output and missing
// objects all leave this path visible.
fn replayed(root: &Path, local: &Entry, main: &Entry, budget: &mut usize) -> bool {
    if *budget == 0
        || !matches!(local.mode, "100644" | "100755")
        || local.mode != main.mode
        || local.old_mode != local.mode
        || main.old_mode != main.mode
        || local.old_object == main.old_object
    {
        return false;
    }
    *budget -= 1;
    replay(root, local, main) == Some(true)
}

/// Whether merging the topic's edit into the upstream parent gives what was
/// published, and undoing it gives that parent back. The undo excludes
/// changes already present on both sides before the replay.
fn replay(root: &Path, local: &Entry, main: &Entry) -> Option<bool> {
    let copies = Copies::new()?;
    let blob = |object: &str| bounded(git(root).args(["cat-file", "blob", object]), "");
    let (parent, published) = (blob(main.old_object)?, blob(main.object)?);
    let fork = copies.write("fork", &blob(local.old_object)?)?;
    let topic = copies.write("topic", &blob(local.object)?)?;
    let merge = |ours: &Path, ancestor: &Path, theirs: &Path| {
        let mut cmd = git(root);
        cmd.args(["merge-file", "-p"]);
        bounded(cmd.args([ours, ancestor, theirs]), "")
    };
    let parent_file = copies.write("parent", &parent)?;
    if merge(&topic, &fork, &parent_file)? != published {
        return Some(false);
    }
    let published_file = copies.write("published", &published)?;
    Some(merge(&published_file, &topic, &fork)? == parent)
}

/// A private folder for the versions of one file being replayed, removed
/// when dropped. `merge-file --object-id` would need no copies, but Git
/// 2.53.0 crashes on it in a linked worktree and Git before 2.43 lacks it.
struct Copies(PathBuf);

impl Copies {
    fn new() -> Option<Self> {
        let name = format!("substate-replay-{}", crate::random_id()?);
        let path = std::env::temp_dir().join(name);
        let mut dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        dir.create(&path).ok()?;
        Some(Self(path))
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Option<PathBuf> {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).ok()?;
        Some(path)
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compare(root: &Path, edges: &str) -> Option<Vec<u8>> {
    let mut cmd = git(root);
    cmd.args([
        "diff-tree",
        "--stdin",
        "--always",
        "--format=%x00%H %P",
        "-r",
        "-z",
        "--raw",
        "--no-abbrev",
        "--no-renames",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=none",
    ]);
    bounded(&mut cmd, edges)
}

pub(super) fn bounded(cmd: &mut std::process::Command, edges: &str) -> Option<Vec<u8>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;
    let mut bytes = Vec::new();
    // Drain while writing. Either pipe may fill before all pairs are sent.
    let result = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(edges.as_bytes()));
        let read = stdout.take(LIMIT + 1).read_to_end(&mut bytes);
        writer.join().ok()?.ok()?;
        read.ok()
    });
    if child.wait().ok()?.success() && result? as u64 <= LIMIT {
        Some(bytes)
    } else {
        None
    }
}

fn parse<'a>(raw: &'a str, edges: &str) -> Option<Graph<'a>> {
    let mut fields = raw.split_terminator('\0').peekable();
    let mut graph = Graph::new();
    for expected in edges.lines() {
        if !fields.next()?.is_empty() {
            return None;
        }
        let edge = fields.next()?;
        if edge != expected {
            return None;
        }
        let (id, parent) = edge.split_once(' ')?;
        let mut changed = BTreeMap::new();
        // Raw records contain old mode, new mode, old ID, new ID and
        // status. Each path is a separate, unquoted, NUL-delimited field.
        while let Some(record) = fields.next_if(|field| !field.is_empty()) {
            let mut attrs = record
                .trim_start()
                .strip_prefix(':')?
                .split_ascii_whitespace();
            let old_mode = attrs.next()?;
            let mode = attrs.next()?;
            let old_object = attrs.next()?;
            let object = attrs.next()?;
            changed.insert(
                fields.next()?,
                Entry {
                    raw: record.trim_start(),
                    old_mode,
                    old_object,
                    mode,
                    object,
                },
            );
        }
        graph.entry(id).or_default().push(Parent {
            id: parent,
            changed,
        });
    }
    fields.next().is_none().then_some(graph)
}

fn resolve<'a>(graph: &Graph<'a>, head: &'a str, path: &str) -> Option<Change> {
    let mut pending = vec![head];
    let mut visited = BTreeSet::new();
    let mut result = None;
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        let parents = graph.get(id)?;
        // Follow every parent that already had this exact tree entry.
        // Reconverging paths are fine. Independent writes of identical
        // bytes lead to different terminal commits and are ambiguous.
        let before = pending.len();
        for parent in parents {
            if !parent.changed.contains_key(path) {
                pending.push(parent.id);
            }
        }
        if pending.len() == before {
            if result.is_some() {
                return None;
            }
            let entry = parents.first()?.changed.get(path)?;
            result = Some(Change {
                commit: id.into(),
                mode: entry.mode.into(),
                object: entry.object.into(),
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn copies_are_private_and_go_when_the_replay_ends() {
        use std::os::unix::fs::PermissionsExt;
        let copies = Copies::new().unwrap();
        let file = copies.write("topic", b"source").unwrap();
        let dir = copies.0.clone();
        let mode = dir.metadata().unwrap().permissions().mode();
        drop(copies);
        assert_eq!(mode & 0o777, 0o700);
        assert!(!file.exists() && !dir.exists());
    }
}
