//! Discovery and review stay offline. Preview reads live state. Publishing only stages a proposal.
use super::{review, scan, sources};
use crate::watch;
use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::path::Path;
use substate_protocol::{
    dashboard::{MAX_REPORTS, PROPOSAL_KEY},
    keys::{Operation, Record},
};

fn propose(revision: &str, candidates: &[sources::Candidate]) -> review::Plan {
    let mut keys = BTreeSet::new();
    let reports = candidates
        .iter()
        .filter_map(|source| {
            let key = source.key.as_ref()?;
            if watch::validate_key(key).is_err() || !keys.insert(key) {
                return None;
            }
            let label = key
                .replace(['/', '-', '_'], " ")
                .trim()
                .chars()
                .take(120)
                .collect::<String>();
            Some(review::Report {
                key: key.clone(),
                path: source.path.clone(),
                line: source.line,
                label: if label.trim().is_empty() {
                    "Status".into()
                } else {
                    label.trim().into()
                },
            })
        })
        .take(MAX_REPORTS)
        .collect();
    review::Plan {
        version: 1,
        revision: revision.to_owned(),
        reports,
    }
}

fn input() -> io::Result<review::Plan> {
    let mut bytes = vec![];
    io::stdin()
        .lock()
        .take(super::MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > super::MAX_BYTES {
        return Err(io::Error::other("plan exceeds 32 KiB"));
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| io::Error::other("expected a plan JSON object on stdin"))
}

pub(super) fn run(root: &Path, args: &[&str], json: bool) -> io::Result<()> {
    if let ["--publish", "--if-version", version, "--session", name] = args {
        if !json || name.is_empty() || name.starts_with('-') {
            return Err(io::Error::other("expected --session NAME --json"));
        }
        return publish(root, name, version);
    }
    let session = match args {
        ["--propose" | "--review"] => None,
        ["--preview", "--session", name] if !name.is_empty() && !name.starts_with('-') => {
            Some(*name)
        }
        _ => {
            return Err(io::Error::other(
                "usage: substate discover (--propose | --review | --preview --session NAME) [--json] or substate discover --publish --if-version N --session NAME --json",
            ));
        }
    };
    let revision = scan::head(root).ok_or_else(|| io::Error::other("cannot read HEAD"))?;
    let candidates = sources::scan(root, &revision)?;
    let plan = if args == ["--propose"] {
        propose(&revision, &candidates)
    } else {
        input()?
    };
    if args != ["--propose"] || !plan.reports.is_empty() {
        review::validate(&plan, &revision, &candidates)?;
    }
    let mut states = std::collections::BTreeMap::new();
    if let Some(name) = session {
        let reader = watch::Reader::open(name)?;
        for report in &plan.reports {
            states.insert(
                &report.key,
                reader.status(&report.key).map_err(io::Error::other)?,
            );
        }
        if !reader.active()? {
            return Err(io::Error::other("session changed during preview"));
        }
    }
    if scan::head(root).as_ref() != Some(&revision) {
        return Err(io::Error::other("HEAD changed. Run discovery again"));
    }
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({
                "plan":plan,"candidates":candidates,"states":states,"applied":false
            }),
        )?;
        return writeln!(out);
    }
    render(&mut out, &plan, &states, candidates.len())
}

fn publish(root: &Path, name: &str, version: &str) -> io::Result<()> {
    let if_version = version
        .parse()
        .map_err(|_| io::Error::other("invalid proposal version"))?;
    let plan = input()?;
    let revision = scan::head(root).ok_or_else(|| io::Error::other("cannot read HEAD"))?;
    review::validate(&plan, &revision, &sources::scan(root, &revision)?)?;
    let operation = Operation::Set {
        key: PROPOSAL_KEY.into(),
        value: serde_json::to_value(&plan)?,
        commit: None,
        detail: None,
        link: None,
        paths: Vec::new(),
        if_version: Some(if_version),
    };
    operation.validate().map_err(io::Error::other)?;
    if scan::head(root).as_ref() != Some(&revision) {
        return Err(io::Error::other("HEAD changed. Run discovery again"));
    }
    watch::write(PROPOSAL_KEY, operation, name)
}

fn render(
    out: &mut impl Write,
    plan: &review::Plan,
    states: &std::collections::BTreeMap<&String, Option<Record>>,
    count: usize,
) -> io::Result<()> {
    let revision = &plan.revision;
    writeln!(out, "{} · Nothing enabled", revision)?;
    for item in &plan.reports {
        writeln!(
            out,
            "{} · {} · {}:{}",
            item.label,
            item.key,
            item.path.escape_default(),
            item.line
        )?;
        if let Some(record) = states.get(&item.key) {
            match record {
                Some(r) => {
                    write!(out, "  Reported · {}", r.status.escape_default())?;
                    if let Some(commit) = &r.commit {
                        write!(out, " · {}", commit.escape_default())?;
                        if commit != revision {
                            write!(out, " (different revision)")?;
                        }
                    } else {
                        write!(out, " · revision unknown")?;
                    }
                    writeln!(out)?;
                }
                None => writeln!(out, "  No report yet")?,
            }
        }
    }
    if plan.reports.is_empty() {
        writeln!(out, "No status keys resolved.")?;
    }
    writeln!(
        out,
        "{} source candidates. Inspect --json for evidence and unresolved keys.",
        count
    )
}
