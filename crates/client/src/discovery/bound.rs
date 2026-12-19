//! Read explicit bindings or opt into checking the suggested set at HEAD.
//! Each poll reads independent status versions.
use super::{Report, scan};
use crate::{identity, watch};
use rustix::process::getppid;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;
use substate_protocol::keys::Record;

pub(super) const LIMIT: usize = 8;
pub(super) const USAGE: &str = "usage: substate discover --check [--watch] [--session NAME] [--json] or substate discover --bind NODE KEY [--bind NODE KEY ...] [--watch] [--session NAME] --json";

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
                watch::named_key(key).map_err(io::Error::other)?;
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
        writeln!(out)?;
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
            status: watch::project(binding.key, record)?,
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
    let caller = getppid();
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
    let mut delay = 1;
    loop {
        let records = plan
            .bindings
            .iter()
            .map(|b| reader.status(b.key))
            .collect::<Result<Vec<_>, _>>();
        if !reader.active()? {
            return Err(io::Error::other("session changed during status read"));
        }
        if scan::head(root).as_ref() != Some(&report.revision) {
            return Err(io::Error::other(
                "HEAD changed. Rediscover the workflow before watching again",
            ));
        }
        match records {
            Err("service unavailable") if plan.follow => delay = (delay * 2).min(16),
            Err(error) => return Err(io::Error::other(error)),
            Ok(records) => {
                emit(
                    report,
                    &plan.bindings,
                    &records,
                    &mut previous,
                    json,
                    &mut out,
                )?;
                delay = 1;
            }
        }
        if !plan.follow || !watch::connected(&stdout, caller, delay)? || !reader.active()? {
            return Ok(());
        }
    }
}
