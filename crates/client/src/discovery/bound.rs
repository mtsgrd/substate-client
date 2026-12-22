//! Read explicit bindings or opt into checking the suggested set at HEAD.
//! Subscribe to independent status versions and guard the local graph revision.
use super::{Report, scan};
use crate::{identity, watch};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;
use substate_client::remote::Update;
use substate_protocol::keys::Record;
use substate_protocol::wire::Selector;

pub(super) const LIMIT: usize = Selector::MAX_STATUSES;
pub(super) const USAGE: &str = "usage: substate discover --check [--watch] [--session NAME] [--json] or substate discover [--bazel PATH] --bind NODE KEY [--bind NODE KEY ...] [--watch] [--session NAME] [--json]";

struct Binding<'a> {
    node: &'a str,
    key: &'a str,
    downstream: Vec<&'a str>,
}

struct Plan<'a> {
    bindings: Vec<Binding<'a>>,
    name: Option<&'a str>,
    follow: bool,
}

fn plan<'a>(report: &'a Report, args: &[&'a str]) -> io::Result<Plan<'a>> {
    let mut expanded = vec![];
    let mut args = if let ["--check", flags @ ..] = args {
        if flags.contains(&"--bind") {
            return Err(io::Error::other("choose --check or explicit --bind pairs"));
        }
        for proposal in &report.binding_suggestions {
            expanded.extend(["--bind", proposal.node.as_str(), proposal.key.as_str()]);
        }
        expanded.extend_from_slice(flags);
        expanded.as_slice()
    } else {
        args
    };
    let mut nodes = BTreeMap::new();
    let mut keys = BTreeSet::new();
    let mut name = None;
    let mut follow = false;
    while !args.is_empty() {
        match args {
            ["--bind", node, key, rest @ ..] if nodes.len() < LIMIT && !key.starts_with("--") => {
                watch::validate_key(key).map_err(io::Error::other)?;
                let downstream = report.graph.downstream(node).ok_or_else(|| {
                    io::Error::other("unknown node ID. See substate discover --json")
                })?;
                let binding = Binding {
                    node,
                    key,
                    downstream,
                };
                if nodes.insert(*node, binding).is_some() || !keys.insert(*key) {
                    return Err(io::Error::other(
                        "each node and key must be bound only once",
                    ));
                }
                args = rest;
            }
            ["--watch", rest @ ..] if !follow => {
                follow = true;
                args = rest;
            }
            ["--session", session, rest @ ..]
                if name.is_none() && !session.starts_with("--") && !session.is_empty() =>
            {
                name = Some(*session);
                args = rest;
            }
            _ => return Err(io::Error::other(USAGE)),
        }
    }
    Ok(Plan {
        bindings: nodes.into_values().collect(),
        name,
        follow,
    })
}

#[derive(Serialize)]
struct State<'a> {
    node: &'a str,
    downstream: &'a [&'a str],
    revision_match: Option<bool>,
    freshness: &'static str,
    #[serde(flatten)]
    status: watch::Snapshot<'a>,
}

fn freshness(present: bool, revision_match: Option<bool>) -> &'static str {
    match revision_match {
        Some(true) => "current",
        Some(false) => "stale",
        None if present => "unversioned",
        None => "awaiting",
    }
}

// A published status can be arbitrary. Never infer permission or a successful
// check from a matching revision, a familiar key or a custom status.
fn guidance(freshness: &str, status: Option<&str>) -> &'static str {
    match (freshness, status) {
        ("awaiting", _) => "Confirm the key and publisher before waiting.",
        ("stale", _) => "Look for a result for this HEAD.",
        ("unversioned", _) => "Verify which commit the publisher checked.",
        ("current", Some("failed" | "failure" | "error")) => {
            "Inspect the failure before relying on this result."
        }
        ("current", Some("running" | "pending" | "queued")) => "Use --watch to follow the result.",
        _ => "Verify the source and what the result covers.",
    }
}

fn render(
    report: &Report,
    bindings: &[Binding<'_>],
    states: &[State<'_>],
    records: &[Option<Record>],
    out: &mut impl Write,
) -> io::Result<()> {
    for warning in &report.warnings {
        writeln!(out, "{warning}")?;
    }
    if bindings.is_empty() {
        return writeln!(
            out,
            "No suggested bindings at HEAD. Run substate discover to inspect the graph."
        );
    }
    writeln!(out, "Workflow status at {}", report.revision)?;
    for ((binding, state), record) in bindings.iter().zip(states).zip(records) {
        write!(
            out,
            "  {:<11} {} → {}",
            state.freshness, binding.node, binding.key
        )?;
        if let Some(record) = record {
            write!(out, "  {}", record.status.escape_default())?;
            if let Some(commit) = &record.commit {
                write!(out, "  {}", commit.escape_default())?;
            }
        }
        writeln!(out, "  ({} downstream)", binding.downstream.len())?;
        writeln!(
            out,
            "    {}",
            guidance(state.freshness, record.as_ref().map(|r| r.status.as_str()))
        )?;
    }
    Ok(())
}

fn emit(
    report: &Report,
    bindings: &[Binding<'_>],
    records: &[Option<Record>],
    previous: &mut Option<Vec<u64>>,
    json: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let versions: Vec<_> = records
        .iter()
        .map(|r| r.as_ref().map_or(0, |r| r.version))
        .collect();
    if let Some(last) = previous.as_ref() {
        if &versions == last {
            return Ok(());
        }
        if versions.iter().zip(last).any(|(new, old)| new < old) {
            return Err(io::Error::other(
                "status version regressed. Reopen the graph reader",
            ));
        }
    }
    let mut changed = vec![];
    let mut affected = BTreeSet::new();
    let mut states = vec![];
    for (i, (binding, record)) in bindings.iter().zip(records).enumerate() {
        if previous.as_ref().is_some_and(|last| last[i] != versions[i]) {
            changed.push(binding.node);
            affected.extend(binding.downstream.iter().copied());
        }
        let record = record.as_ref();
        let revision_match = record
            .and_then(|r| r.commit.as_ref())
            .map(|commit| commit.eq_ignore_ascii_case(&report.revision));
        states.push(State {
            node: binding.node,
            downstream: &binding.downstream,
            freshness: freshness(record.is_some(), revision_match),
            revision_match,
            status: watch::project(binding.key, record).without_detail(),
        });
    }
    if json {
        let snapshot = serde_json::json!({
            "revision":report.revision, "warnings":report.warnings, "initial":previous.is_none(),
            "bindings":states, "changed":changed, "affected":affected,
        });
        serde_json::to_writer(&mut *out, &snapshot)?;
        writeln!(out)?;
    } else {
        render(report, bindings, &states, records, out)?;
    }
    out.flush()?;
    *previous = Some(versions);
    Ok(())
}

pub(super) fn run(root: &Path, report: &Report, args: &[&str], json: bool) -> io::Result<()> {
    let plan = plan(report, args)?;
    if plan.bindings.is_empty() {
        return emit(report, &[], &[], &mut None, json, &mut io::stdout().lock());
    }
    let session = match plan.name {
        Some(name) => name.to_owned(),
        None => identity::default_session()?.0,
    };
    let reader = watch::Reader::open(&session)?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut previous = None;
    let verify = || {
        if scan::head(root).as_ref() != Some(&report.revision) {
            return Err(io::Error::other(
                "HEAD changed. Rediscover the workflow before watching again",
            ));
        }
        Ok(())
    };
    let mut render = |records: &[Option<Record>]| {
        emit(
            report,
            &plan.bindings,
            records,
            &mut previous,
            json,
            &mut out,
        )
    };
    if plan.follow {
        let keys = plan.bindings.iter().map(|b| b.key.to_owned()).collect();
        return reader.follow_checked(Selector::Statuses(keys), verify, |update| {
            let Update::Statuses(records) = update else {
                return Err(io::Error::other("expected named statuses"));
            };
            render(&records)
        });
    }
    let records = plan
        .bindings
        .iter()
        .map(|b| reader.status(b.key))
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    if !reader.active()? {
        return Err(io::Error::other("session changed during status read"));
    }
    verify()?;
    render(&records)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(status: Option<&str>, commit: Option<&str>) -> String {
        let report = Report {
            revision: "a".repeat(40),
            ..Report::default()
        };
        let binding = Binding {
            node: "npm/package.json#build",
            key: "test/build",
            downstream: vec!["npm/package.json#ci"],
        };
        let record = status.map(|value| {
            serde_json::from_value(serde_json::json!({
                "key":binding.key, "status":value, "commit":commit, "detail":"PRIVATE",
                "link":"https://PRIVATE.example", "holders":[], "queue":[],
                "slots":0, "term":0, "version":1, "position":1,
                "source":{"kind":"session","id":"builder","at":1}
            }))
            .unwrap()
        });
        let mut bytes = vec![];
        emit(&report, &[binding], &[record], &mut None, false, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn distinguishes_missing_and_unverified_results_from_current_failures() {
        let head = "a".repeat(40);
        let other = "b".repeat(40);
        for (status, revision, expected) in [
            (None, None, "Confirm the key"),
            (Some("passed"), Some(other.as_str()), "result for this HEAD"),
            (Some("failed"), None, "which commit"),
            (Some("failed"), Some(head.as_str()), "Inspect the failure"),
            (Some("running"), Some(head.as_str()), "--watch"),
            (Some("custom"), Some(head.as_str()), "Verify the source"),
        ] {
            let text = summary(status, revision);
            assert!(text.contains(expected), "{text}");
            assert!(text.contains("test/build") && text.contains("1 downstream"));
            assert!(!text.contains("PRIVATE"));
        }
    }
}
