//! A bounded commit graph with one explicit tree comparison per parent.
//! Missing edges, including history outside the window, are never proof.
use super::{Change, Scan, git, utf8};
use crate::git::output;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Stdio;

type Graph<'a> = BTreeMap<&'a str, Vec<Parent<'a>>>;

struct Parent<'a> {
    id: &'a str,
    changed: BTreeMap<&'a str, Entry<'a>>,
}

#[derive(PartialEq, Eq)]
struct Entry<'a> {
    raw: &'a str,
    mode: &'a str,
    object: &'a str,
}

const COMMITS: usize = 128;

pub(super) fn history(root: &Path, base: &str, head: &str) -> Option<Scan> {
    let commits = output(
        root,
        &[
            "--no-replace-objects",
            "rev-list",
            "--parents",
            &format!("--max-count={COMMITS}"),
            &format!("{base}..{head}"),
            "--",
        ],
    )
    .ok()?;
    // Ask Git for explicit pairs. A combined merge diff omits paths taken
    // unchanged from either side. An empty parent diff also matters.
    let mut edges = String::new();
    for line in utf8(&commits).ok()?.lines() {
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
        changes: paths
            .iter()
            .filter_map(|path| Some(((*path).to_owned(), resolve(&graph, head, path)?)))
            .collect(),
        touched: paths.iter().map(|path| (*path).to_owned()).collect(),
        complete: utf8(&commits).ok()?.lines().count() < COMMITS,
    })
}

/// Verify both sides of every changed entry, including mode and deletion.
/// A matching subject, patch-id or final file alone cannot prove a copy.
pub(super) fn equivalent(root: &Path, pairs: &BTreeMap<&str, &str>) -> Option<super::Origins> {
    let ids: BTreeSet<_> = pairs.iter().flat_map(|(&a, &b)| [a, b]).collect();
    if ids.is_empty() {
        return None;
    }
    let mut cmd = git(root);
    cmd.args(["--no-replace-objects", "rev-list", "--no-walk", "--parents"])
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

fn compare(root: &Path, edges: &str) -> Option<Vec<u8>> {
    let mut cmd = git(root);
    cmd.args([
        "--no-replace-objects",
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
            let mode = attrs.nth(1)?;
            let object = attrs.nth(1)?;
            changed.insert(
                fields.next()?,
                Entry {
                    raw: record.trim_start(),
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
