//! Present evidence from the graph separately from review-only suggestions.
mod actions;
mod bazel;
mod bound;
mod commands;
mod config;
mod parse;
mod review;
mod scan;
mod scripts;
mod sources;
mod suggest;

pub(super) use scan::git_bounded;
use scan::scan;
use serde::Serialize;
use std::io::{self, Write};
use std::path::Path;
use substate_client::workflow::{Graph, Relation, split_id};

const MAX_WORKFLOWS: usize = 16;
const MAX_BYTES: u64 = 32 * 1024;
const REVIEW: &str =
    "Review these dependencies before connecting failure notifications. Nothing enabled.";

#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Edge {
    producer: String,
    consumer: String,
    url: String,
    revision: String,
}

#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Flow {
    producer: String,
    consumer: String,
    output: String,
}

#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Located<T> {
    workflow: String,
    #[serde(flatten)]
    edge: T,
}

type Publishers = std::collections::BTreeMap<String, std::collections::BTreeSet<String>>;

#[derive(Default, Serialize)]
struct Report {
    revision: String,
    graph: Graph,
    warnings: Vec<&'static str>,
    workflows: usize,
    scripts: usize,
    ambiguous: usize,
    dependencies: Vec<Located<Flow>>,
    suggestions: Vec<Located<Edge>>,
    publishers: Publishers,
    binding_suggestions: Vec<suggest::Proposal>,
}

impl Located<Edge> {
    fn describe(&self) -> String {
        let Edge {
            producer,
            consumer,
            url,
            revision,
        } = &self.edge;
        format!(
            "{}: {producer} → {consumer} (URL: {url}, commit: {revision})",
            self.workflow
        )
    }
}

pub(super) fn suggestion(root: &Path) -> Option<String> {
    let report = scan(root)?;
    let bindings = suggest::command(&report.binding_suggestions);
    let Some(first) = report.suggestions.first() else {
        if bindings.is_some() {
            return bindings;
        }
        if report
            .graph
            .links()
            .any(|(_, _, r)| matches!(r, Relation::Invokes))
        {
            return Some(
                "Found package script dependencies. Run substate discover to inspect them."
                    .to_owned(),
            );
        }
        return (report.ambiguous == 0 && !report.dependencies.is_empty()).then(|| {
            "Found job outputs used by downstream steps. Run substate discover to inspect them."
                .to_owned()
        });
    };
    let more = match report.suggestions.len() {
        1 => String::new(),
        count => format!("\nRun substate discover to review all {count} suggestions."),
    };
    let prefix = bindings.map(|s| format!("{s}\n")).unwrap_or_default();
    Some(format!(
        "{prefix}Suggestion: {}\n{REVIEW}{more}",
        first.describe()
    ))
}

pub(super) fn run(args: &[&str]) -> io::Result<()> {
    let mut options = args.to_vec();
    let json = if let Some(i) = options.iter().position(|v| *v == "--json") {
        options.remove(i);
        true
    } else {
        false
    };
    let args = options.as_slice();
    if matches!(
        args,
        ["--propose" | "--review" | "--preview" | "--publish", ..]
    ) {
        let (root, _) =
            crate::git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
        return config::run(&root, args, json);
    }
    let (path, args) = match args {
        ["--bazel", path, rest @ ..]
            if !path.starts_with("--") && matches!(rest, [] | ["--bind", ..]) =>
        {
            (Some(*path), rest)
        }
        ["--bazel", ..] => {
            return Err(io::Error::other(
                "usage: substate discover --bazel PATH [--bind NODE KEY ...] [--json]",
            ));
        }
        _ => (None, args),
    };
    let live = matches!(args, ["--check" | "--bind", ..]);
    let query = match args {
        _ if live => None,
        [] => None,
        [direction @ ("--upstream" | "--downstream"), id] => Some((*direction, *id)),
        _ => {
            return Err(io::Error::other(format!(
                "usage: substate discover [--upstream ID | --downstream ID] [--json]\n{}",
                bound::USAGE
            )));
        }
    };
    let (root, _) =
        crate::git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
    if let Some(path) = path {
        return bazel_impact(&root, path, args, json);
    }
    let report = scan(&root).ok_or_else(|| {
        io::Error::other(
            "could not safely inspect committed workflows. Check HEAD, YAML and scan limits.",
        )
    })?;
    if live {
        return bound::run(&root, &report, args, json);
    }
    let mut out = io::stdout().lock();
    if let Some((direction, id)) = query {
        let ids = if direction == "--upstream" {
            report.graph.upstream(id)
        } else {
            report.graph.downstream(id)
        }
        .ok_or_else(|| io::Error::other("unknown node ID. See substate discover --json"))?;
        if json {
            serde_json::to_writer(
                &mut out,
                &serde_json::json!({
                    "revision":report.revision, "nodes":ids, "warnings":report.warnings
                }),
            )?;
            return writeln!(out);
        }
        for warning in &report.warnings {
            writeln!(out, "{warning}")?;
        }
        for node in ids {
            writeln!(out, "{node}")?;
        }
        return Ok(());
    }
    if json {
        serde_json::to_writer(&mut out, &report)?;
        return writeln!(out);
    }
    render(&report, &mut out)
}

fn bazel_impact(root: &Path, path: &str, args: &[&str], json: bool) -> io::Result<()> {
    let revision = scan::head(root).ok_or_else(|| io::Error::other("cannot read HEAD"))?;
    let impact = bazel::query(root, path)?;
    if scan::head(root).as_ref() != Some(&revision) {
        return Err(io::Error::other(
            "HEAD changed during Bazel query. Run discovery again.",
        ));
    }
    let report = Report {
        revision,
        graph: impact.graph,
        warnings: vec![
            "Bazel queried the working tree. Commit matches only compare against HEAD and cannot cover local edits.",
        ],
        ..Report::default()
    };
    if !args.is_empty() {
        return bound::run(root, &report, args, json);
    }
    let mut out = io::stdout().lock();
    if json {
        let tests = impact
            .tests
            .iter()
            .map(|label| {
                serde_json::json!({
                    "label": label, "node": bazel::node(label)
                })
            })
            .collect::<Vec<_>>();
        serde_json::to_writer(
            &mut out,
            &serde_json::json!({
                "revision":report.revision, "basis":"worktree", "file":impact.file,
                "graph":report.graph, "tests":tests, "warnings":report.warnings
            }),
        )?;
        return writeln!(out);
    }
    writeln!(out, "{}", report.warnings[0])?;
    writeln!(
        out,
        "{} affected test targets for {}",
        impact.tests.len(),
        impact.file
    )?;
    for label in impact.tests {
        writeln!(out, "  {label}  {}", bazel::node(&label))?;
    }
    Ok(())
}

fn render(report: &Report, mut out: impl Write) -> io::Result<()> {
    for warning in &report.warnings {
        writeln!(out, "{warning}")?;
    }
    let plural = |n| if n == 1 { "" } else { "s" };
    writeln!(
        out,
        "Inspected {} Actions workflow{} and {} package script{} at HEAD.",
        report.workflows,
        plural(report.workflows),
        report.scripts,
        plural(report.scripts)
    )?;
    let mut previous = None;
    for (from, to, relation) in report.graph.links() {
        let (_, source, producer) = split_id(from).expect("validated graph ID");
        let (_, target, consumer) = split_id(to).expect("validated graph ID");
        if previous != Some(source) {
            writeln!(out, "\n{source}")?;
            previous = Some(source);
        }
        match relation {
            Relation::Output(output) => writeln!(out, "  {producer}.{output} → {consumer}")?,
            Relation::Needs => writeln!(out, "  {producer} → {consumer} (job order)")?,
            Relation::Invokes if source == target => {
                writeln!(out, "  {producer} → {consumer} (script call)")?
            }
            Relation::Invokes => writeln!(out, "  {producer} → {target}#{consumer} (script call)")?,
        }
    }
    if !report.publishers.is_empty() {
        writeln!(out, "\nPublisher commands found at HEAD")?;
        for (node, keys) in &report.publishers {
            for key in keys {
                writeln!(out, "  {node} → {key}")?;
            }
        }
    }
    if previous.is_none() {
        return writeln!(out, "No supported dependencies found.");
    }
    if report.ambiguous > 0 {
        writeln!(
            out,
            "Skipped suggestions with competing job IDs ({})",
            report.ambiguous
        )?;
    }
    if let Some(command) = suggest::command(&report.binding_suggestions) {
        writeln!(out, "\n{command}")?;
    }
    if report.suggestions.is_empty() {
        return Ok(());
    }
    writeln!(out, "\nPossible failure notifications")?;
    for proposal in &report.suggestions {
        writeln!(out, "  {}", proposal.describe())?;
    }
    writeln!(out, "{REVIEW}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    const WORKFLOW: &str = r#"name: Preview
on: push
jobs:
  preview:
    runs-on: ubuntu-latest
    outputs:
      url: ${{ steps.deploy.outputs.url }}
      commit: ${{ github.sha }}
    steps:
      - id: deploy
        run: ./deploy
  login:
    needs: preview
    runs-on: ubuntu-latest
    env:
      BASE_URL: ${{ needs.preview.outputs.url }}
      EXPECTED_COMMIT: ${{ needs.preview.outputs.commit }}
    steps:
      - run: ./login "$BASE_URL" "$EXPECTED_COMMIT"
"#;

    fn matches_handoff(text: &str) -> bool {
        actions::analyze(text).is_some_and(|(_, suggestions, _)| !suggestions.is_empty())
    }

    #[test]
    fn requires_both_inputs_from_one_job() {
        assert!(matches_handoff(WORKFLOW));
        for (old, new) in [
            ("needs: preview", "needs: other"),
            ("github.sha", "github.ref"),
            ("./login", "echo #"),
            ("./login", "echo 'ignore"),
            ("steps.deploy", "steps.unknown"),
            ("needs.preview.outputs.url", "needs.unrelated.outputs.url"),
            (
                "needs.preview.outputs.commit",
                "needs.unrelated.outputs.commit",
            ),
            ("$EXPECTED_COMMIT", "$REF"),
            ("    env:", "    env:\n      BASE_URL: other"),
            ("    outputs:", "    outputs: &sentinel"),
            ("jobs:", "jobs: |"),
        ] {
            assert!(!matches_handoff(&WORKFLOW.replace(old, new)), "{old}");
        }
    }

    fn command(root: &Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .current_dir(root)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null"
                ])
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    #[test]
    fn reads_only_committed_blobs_and_suppresses_duplicate_publishers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let workflows = root.join(".github/workflows");
        fs::create_dir_all(&workflows).unwrap();
        command(root, &["init"]);
        let preview = workflows.join("preview.yml");
        fs::write(&preview, WORKFLOW).unwrap();
        command(root, &["add", "."]);
        assert!(suggestion(root).is_none());
        command(root, &["commit", "-m", "fixture"]);
        fs::write(&preview, "not the committed content").unwrap();
        let duplicate = workflows.join("other.yaml");
        fs::write(&duplicate, WORKFLOW).unwrap();
        let message = suggestion(root).unwrap();
        assert!(message.contains("preview → login") && message.ends_with(REVIEW));
        command(root, &["add", ".github/workflows/other.yaml"]);
        command(root, &["commit", "-m", "ambiguous"]);
        assert!(suggestion(root).is_none());
        fs::write(&duplicate, "#".repeat(33 * 1024)).unwrap();
        command(root, &["add", ".github/workflows/other.yaml"]);
        command(root, &["commit", "-m", "oversize"]);
        assert!(suggestion(root).is_none());
    }
}
