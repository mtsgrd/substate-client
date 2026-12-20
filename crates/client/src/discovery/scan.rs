//! Read a single committed snapshot. Never resolve a reference twice or
//! open a worktree file. Adapters only see bounded, regular Git blobs.
use super::{Located, MAX_BYTES, MAX_WORKFLOWS, Report, actions, scripts};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use substate_client::workflow::{Relation, id};

const PACKAGE: &str = "package.json";
const MAX_CALLS: usize = 64;
const MAX_PUBLISHERS: usize = 64;

fn git(root: &Path, args: &[&str]) -> Option<String> {
    git_bounded(root, args, MAX_BYTES)
}

pub(super) fn git_bounded(root: &Path, args: &[&str], limit: u64) -> Option<String> {
    let mut child = Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args(["--no-replace-objects", "--no-optional-locks"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut output = String::new();
    let result = child
        .stdout
        .take()?
        .take(limit + 1)
        .read_to_string(&mut output);
    if child.wait().ok()?.success() && result.ok()? as u64 <= limit {
        Some(output)
    } else {
        None
    }
}

fn blob(root: &Path, header: &str) -> Option<String> {
    let oid = header
        .strip_prefix("100644 blob ")
        .or_else(|| header.strip_prefix("100755 blob "))?;
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    git(root, &["cat-file", "blob", oid])
}

#[derive(Default)]
struct Scan {
    report: Report,
    job_counts: BTreeMap<String, usize>,
    calls: BTreeSet<(String, String)>,
}

impl Scan {
    fn actions(&mut self, path: &str, body: &str) -> Option<()> {
        self.report.workflows += 1;
        if self.report.workflows > MAX_WORKFLOWS {
            return None;
        }
        let (jobs, suggestions, calls) = actions::scan(body, |job, key| {
            self.report
                .publishers
                .entry(id("actions", path, job))
                .or_default()
                .insert(key);
        })?;
        for name in &jobs.nodes {
            *self
                .job_counts
                .entry(name.to_ascii_lowercase())
                .or_default() += 1;
        }
        self.report.graph.add("actions", path, jobs).ok()?;
        for edge in suggestions {
            self.report.suggestions.push(Located {
                workflow: path.to_owned(),
                edge,
            });
        }
        for (script, job) in calls {
            self.calls.insert((script, id("actions", path, &job)));
        }
        Some(())
    }

    fn package(&mut self, text: &str) -> Option<()> {
        let mut publishers = super::Publishers::new();
        let scripts = scripts::scan(text, |name, key| {
            publishers
                .entry(id("npm", PACKAGE, name))
                .or_default()
                .insert(key);
        })?;
        let count = scripts.nodes.len();
        let names = scripts.nodes.iter().collect::<BTreeSet<_>>();
        self.calls.retain(|(script, _)| names.contains(script));
        // A malformed or cyclic manifest must not erase valid Actions evidence.
        let mut graph = self.report.graph.clone();
        graph.add("npm", PACKAGE, scripts).ok()?;
        if self.calls.len() > MAX_CALLS {
            self.report
                .warnings
                .push("Skipped cross-source script calls over the scan limit.");
        } else {
            for (script, job) in &self.calls {
                graph
                    .connect(&id("npm", PACKAGE, script), job, Relation::Invokes)
                    .ok()?;
            }
        }
        self.report.publishers.extend(publishers);
        self.report.scripts = count;
        self.report.graph = graph;
        Some(())
    }

    fn finish(mut self) -> Option<Report> {
        let report = &mut self.report;
        // Project the original CLI shape from the graph, never from job order.
        for (from, to, relation) in report.graph.links() {
            if let Relation::Output(output) = relation {
                let (_, path, producer) = substate_client::workflow::split_id(from)?;
                let (_, _, consumer) = substate_client::workflow::split_id(to)?;
                report.dependencies.push(Located {
                    workflow: path.into(),
                    edge: super::Flow {
                        producer: producer.into(),
                        consumer: consumer.into(),
                        output: output.clone(),
                    },
                });
            }
        }
        let before = report.suggestions.len();
        report
            .suggestions
            .retain(|p| self.job_counts.get(&p.edge.consumer.to_ascii_lowercase()) == Some(&1));
        report.ambiguous = before - report.suggestions.len();
        report.dependencies.sort();
        report.suggestions.sort();
        if report.publishers.len() > MAX_PUBLISHERS {
            report
                .warnings
                .push("Skipped binding suggestions over the publisher limit.");
        }
        report.binding_suggestions = super::suggest::propose(report);
        Some(self.report)
    }
}

pub(super) fn head(root: &Path) -> Option<String> {
    let revision = git(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let rev = revision.trim();
    if !matches!(rev.len(), 40 | 64) || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(rev.to_owned())
}

pub(super) fn scan(root: &Path) -> Option<Report> {
    let revision = head(root)?;
    let tree = git(
        root,
        &[
            "ls-tree",
            "-z",
            &revision,
            "--",
            ".github/workflows/",
            PACKAGE,
        ],
    )?;
    let mut scan = Scan::default();
    scan.report.revision = revision;
    let mut manifest = None;
    for entry in tree.split_terminator('\0') {
        let (header, path) = entry.split_once('\t')?;
        if path == PACKAGE {
            manifest = Some(header);
            continue;
        }
        let name = path.strip_prefix(".github/workflows/")?;
        if !name.ends_with(".yml") && !name.ends_with(".yaml") {
            continue;
        }
        if name.len() > 128
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return None;
        }
        scan.actions(path, &blob(root, header)?)?;
    }
    if let Some(header) = manifest
        && blob(root, header)
            .and_then(|text| scan.package(&text))
            .is_none()
    {
        scan.report
            .warnings
            .push("Skipped package.json. Check the file, scan limits and script cycles.");
    }
    scan.finish()
}
