//! Trace direct data flow only. A dependency or an unused env declaration
//! alone says nothing about whether one step consumes both outputs.
use super::{Edge, commands, parse};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use substate_client::workflow::{Fragment, Link, Relation};

type Object = Map<String, Value>;

fn identifier(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

fn needs(job: &Value) -> Option<Vec<&str>> {
    match job.get("needs") {
        None => Some(vec![]),
        Some(Value::String(name)) => Some(vec![name]),
        Some(Value::Array(names)) => names.iter().map(Value::as_str).collect(),
        _ => None,
    }
}

// Keep Actions-specific checks here. Graph::add rejects cycles before
// the scanner can publish suggestions or connect package scripts.
fn dependencies(jobs: &Object) -> Option<BTreeMap<&str, Vec<&str>>> {
    let mut names = BTreeSet::new();
    let mut graph = BTreeMap::new();
    for (name, job) in jobs {
        if !job.is_object() || !identifier(name) || !names.insert(name.to_ascii_lowercase()) {
            return None;
        }
        let parents = needs(job)?;
        let mut unique = BTreeSet::new();
        for &parent in &parents {
            if !jobs.contains_key(parent) || !unique.insert(parent) {
                return None;
            }
        }
        graph.insert(name.as_str(), parents);
    }
    Some(graph)
}

fn expression(value: &str) -> Option<&str> {
    Some(value.trim().strip_prefix("${{")?.strip_suffix("}}")?.trim())
}

fn unconditional(node: &Value) -> bool {
    ["if", "strategy", "continue-on-error"]
        .iter()
        .all(|key| node.get(key).is_none())
}

fn step_output<'a>(job: &Value, source: &'a str) -> Option<&'a str> {
    let (id, output) = source.strip_prefix("steps.")?.split_once(".outputs.")?;
    if !identifier(id) || !identifier(output) {
        return None;
    }
    let mut matching = job["steps"]
        .as_array()?
        .iter()
        .filter(|s| s["id"].as_str().is_some_and(|v| v.eq_ignore_ascii_case(id)));
    let step = matching.next()?;
    (matching.next().is_none()
        && step["id"] == id
        && unconditional(step)
        && (step["uses"].is_string() ^ step["run"].is_string()))
    .then_some(output)
}

fn url_output(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    matches!(
        lower.rsplit(['-', '_']).next(),
        Some("url" | "uri" | "endpoint")
    ) || output.ends_with("Url")
}

fn binding<'a>(job: &'a Value, step: &'a Value, name: &str) -> Option<&'a str> {
    if !identifier(name) || name.contains('-') {
        return None;
    }
    let mut candidates = [job, step]
        .into_iter()
        .filter_map(|scope| scope["env"].as_object())
        .flat_map(|vars| vars.iter())
        .filter(|(k, _)| k.eq_ignore_ascii_case(name));
    let (key, value) = candidates.next()?;
    if key != name || candidates.next().is_some() {
        return None;
    }
    expression(value.as_str()?)
}

// A single invocation with literal ordinary words and fully quoted variables.
// Skip scripts, comments, redirections and shell expansion beyond that subset.
fn inputs<'a>(job: &'a Value, step: &'a Value) -> Option<Vec<&'a str>> {
    if !unconditional(step) {
        return None;
    }
    if step["uses"].is_string() && step.get("run").is_none() {
        return Some(
            step["with"]
                .as_object()?
                .values()
                .filter_map(|value| {
                    let source = expression(value.as_str()?)?;
                    match source.strip_prefix("env.") {
                        Some(name) => binding(job, step, name),
                        None => Some(source),
                    }
                })
                .collect(),
        );
    }
    command_inputs(job, step)
}

fn simple_shell(step: &Value) -> bool {
    step.get("uses").is_none()
        && step
            .get("shell")
            .is_none_or(|shell| matches!(shell.as_str(), Some("bash" | "sh")))
}

fn command_inputs<'a>(job: &'a Value, step: &'a Value) -> Option<Vec<&'a str>> {
    if !simple_shell(step) {
        return None;
    }
    let run = step["run"].as_str()?.trim();
    if run.contains(['\n', '\r']) {
        return None;
    }
    let (program, mut args) = run.split_once(|c: char| c.is_ascii_whitespace())?;
    if !program
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"./-_".contains(&b))
        || matches!(
            program.rsplit('/').next()?,
            "echo" | "printf" | "true" | "false" | "exit"
        )
    {
        return None;
    }
    let mut refs = vec![];
    while !args.is_empty() {
        let (prefix, rest) = args.split_at(args.find(['"', ' ', '\t']).unwrap_or(args.len()));
        if !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"./-_:=".contains(&b))
        {
            return None;
        }
        args = rest.trim_start();
        if let Some(quoted) = args.strip_prefix('"') {
            if !prefix.is_empty() && rest.starts_with('"') && !prefix.ends_with('=') {
                return None;
            }
            let (arg, tail) = quoted.split_once('"')?;
            if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
                return None;
            }
            args = tail.trim_start();
            if let Some(source) = expression(arg) {
                refs.push(source);
            } else {
                let variable = arg.strip_prefix('$')?;
                let name = variable
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .unwrap_or(variable);
                refs.push(binding(job, step, name)?);
            }
        }
    }
    Some(refs)
}

struct Output<'a> {
    producer: &'a str,
    key: &'a str,
    step: Option<&'a str>,
    sha: bool,
}

fn declared<'a>(jobs: &'a Object, parents: &[&str], reference: &'a str) -> Option<Output<'a>> {
    let (producer, key) = reference.strip_prefix("needs.")?.split_once(".outputs.")?;
    let job = jobs.get(producer)?;
    if !parents.contains(&producer) || !unconditional(job) || !identifier(key) {
        return None;
    }
    let outputs = job["outputs"].as_object()?;
    if outputs
        .keys()
        .any(|k| k != key && k.eq_ignore_ascii_case(key))
    {
        return None;
    }
    let value = outputs.get(key)?.as_str()?;
    let source = expression(value);
    let step = match source {
        Some(s) if s.starts_with("steps.") => Some(step_output(job, s)?),
        _ if value.trim().is_empty() || value.contains("steps.") => return None,
        _ => None,
    };
    Some(Output {
        producer,
        key,
        step,
        sha: source == Some("github.sha"),
    })
}

fn pair<'a>(outputs: &[Output<'a>]) -> Option<(&'a str, &'a str, &'a str)> {
    let mut url = None;
    let mut revision = None;
    for output in outputs {
        let slot = if output.sha {
            &mut revision
        } else if output.step.is_some_and(url_output) {
            &mut url
        } else {
            continue;
        };
        if slot.replace((output.producer, output.key)).is_some() {
            return None;
        }
    }
    let (producer, url) = url?;
    let (other, revision) = revision?;
    (producer == other).then_some((producer, url, revision))
}

// Keep each step's evidence together. Two separate steps can establish two
// output links without establishing a single preview handoff.
fn consumed<'a>(
    jobs: &'a Object,
    parents: &[&str],
    job: &'a Value,
    step: &'a Value,
) -> Option<Vec<Output<'a>>> {
    inputs(job, step)?
        .into_iter()
        .filter(|s| s.starts_with("needs."))
        .map(|s| declared(jobs, parents, s))
        .collect()
}

// A checkout of another repository or another revision is not evidence that
// the following command invokes the committed root package's scripts.
fn root_checkout(step: &Value, action: &str) -> bool {
    let Some(tag) = action.strip_prefix("actions/checkout@") else {
        return false;
    };
    !tag.is_empty()
        && tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        && unconditional(step)
        && step.get("run").is_none()
        && step.get("working-directory").is_none()
        && step.get("with").is_none_or(|options| {
            options.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "fetch-depth" | "persist-credentials"))
            })
        })
}

fn root_commands(job: &Value, step: &Value, checked_out: &mut bool) -> commands::Commands {
    if let Some(action) = step["uses"].as_str() {
        if action.to_ascii_lowercase().starts_with("actions/checkout@") {
            *checked_out = root_checkout(step, action);
        }
        return commands::Commands::default();
    }
    if !*checked_out
        || !unconditional(step)
        || !simple_shell(step)
        || step.get("working-directory").is_some()
        || job.get("defaults").is_some()
        || job.get("container").is_some()
    {
        return commands::Commands::default();
    }
    step["run"]
        .as_str()
        .map_or_else(commands::Commands::default, commands::inspect)
}

type Analysis = (Fragment, Vec<Edge>, Vec<(String, String)>);

#[cfg(test)]
pub(super) fn analyze(text: &str) -> Option<Analysis> {
    scan(text, |_, _| {})
}

pub(super) fn scan(text: &str, mut publish: impl FnMut(&str, String)) -> Option<Analysis> {
    let workflow = parse::workflow(text)?;
    let jobs = workflow["jobs"].as_object()?;
    let graph = dependencies(jobs)?;
    let mut fragment = Fragment::default();
    let mut links = BTreeSet::new();
    let mut edges = vec![];
    let mut calls = BTreeSet::new();
    for (consumer, parents) in graph {
        fragment.nodes.push(consumer.to_owned());
        let mut link = |producer: &str, relation| {
            links.insert(Link {
                from: producer.into(),
                to: consumer.into(),
                relation,
            });
        };
        for parent in &parents {
            link(parent, Relation::Needs);
        }
        let job = &jobs[consumer];
        if !unconditional(job) {
            continue;
        }
        let Some(steps) = job["steps"].as_array() else {
            continue;
        };
        let mut candidates = BTreeSet::new();
        let mut checked_out = false;
        for step in steps {
            if workflow.get("defaults").is_none() {
                let commands = root_commands(job, step, &mut checked_out);
                for key in commands.keys {
                    publish(consumer, key);
                }
                for script in commands.calls {
                    calls.insert((script, consumer.to_owned()));
                }
            }
            if parents.is_empty() {
                continue;
            }
            let Some(outputs) = consumed(jobs, &parents, job, step) else {
                continue;
            };
            for output in &outputs {
                link(output.producer, Relation::Output(output.key.into()));
            }
            if let Some(candidate) = pair(&outputs) {
                candidates.insert(candidate);
            }
        }
        if candidates.len() == 1 {
            let (producer, url, revision) = candidates.into_iter().next()?;
            edges.push(Edge {
                producer: producer.into(),
                consumer: consumer.into(),
                url: url.into(),
                revision: revision.into(),
            });
        }
    }
    fragment.links = links.into_iter().collect();
    Some((fragment, edges, calls.into_iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_bounded_ascii_identifiers_are_displayable() {
        assert!(identifier(&"A".repeat(64)));
        for name in ["", "-flag", "a.b", "a b", "a\nb", "ü", &"a".repeat(65)] {
            assert!(!identifier(name));
        }
    }

    fn workflow() -> Value {
        json!({"jobs": {
            "build": {"steps":[{"run":"build"}]},
            "ship-ui": {
                "needs": "build",
                "outputs": {
                    "preview_url": "${{steps.publish.outputs.deployment-url}}",
                    "revision": "${{ github.sha }}"
                },
                "steps": [{"uses":"actions/checkout@v4"}, {"id":"publish","run":"./deploy"}]
            },
            "check": {
                "needs": ["build", "ship-ui"],
                "env": {"SITE":"${{ needs.ship-ui.outputs.preview_url }}"},
                "steps": [
                    {"run":"./prepare"},
                    {"env":{"REF":"${{ needs.ship-ui.outputs.revision }}"},
                     "run":r#"npm run smoke -- --url="$SITE" --ref "${REF}""#}
                ]
            }
        }})
    }

    #[test]
    fn traces_named_outputs_into_one_command_or_action() {
        let named = workflow()["jobs"]["check"]["steps"][1].clone();
        for step in [
            named,
            json!({"uses":"example/check@v1","with": {
                "target":"${{ env.SITE }}", "sha":"${{needs.ship-ui.outputs.revision}}"
            }}),
            json!({"run":r#"./smoke "${{ needs.ship-ui.outputs.preview_url }}" "${{ needs.ship-ui.outputs.revision }}""#}),
        ] {
            let mut workflow = workflow();
            workflow["jobs"]["check"]["steps"][1] = step;
            let (_, edges, _) = analyze(&workflow.to_string()).unwrap();
            let [edge] = &edges[..] else {
                panic!("{} handoffs", edges.len())
            };
            let traced = [&edge.producer, &edge.consumer, &edge.url, &edge.revision];
            assert_eq!(traced, ["ship-ui", "check", "preview_url", "revision"]);
        }
    }

    fn accepted_suggestions(text: &str) -> Option<Vec<Edge>> {
        let (fragment, suggestions, _) = analyze(text)?;
        let mut graph = substate_client::workflow::Graph::default();
        graph.add("actions", "ci.yml", fragment).ok()?;
        Some(suggestions)
    }

    #[test]
    fn skip_ambiguous_or_unverified_handoffs() {
        for (path, value) in [
            ("/jobs/check/needs", json!(["ship-ui", "ship-ui"])),
            ("/jobs/build/needs", json!("check")),
            ("/jobs/ship-ui/strategy", json!({"matrix":{"os":["linux"]}})),
            ("/jobs/ship-ui/steps/1/if", json!("success()")),
            ("/jobs/ship-ui/steps/1/id", json!("other")),
            ("/jobs/ship-ui/outputs/revision", json!("${{ github.ref }}")),
            (
                "/jobs/ship-ui/outputs/preview_url",
                json!("${{ steps.publish.outputs.token }}"),
            ),
            ("/jobs/check/steps/1/env/SITE", json!("override")),
            (
                "/jobs/check/steps/1/env/REF",
                json!("${{ needs.build.outputs.revision }}"),
            ),
            (
                "/jobs/check/steps/1/run",
                json!(r#"./check "$SITE" # "$REF""#),
            ),
            (
                "/jobs/check/steps/1/run",
                json!(r#"./check "$SITE" && ./other "$REF""#),
            ),
            ("/jobs/check/steps/1/run", json!(r#"echo "$SITE" "$REF""#)),
            ("/jobs/check/steps/1/run", json!(r#"./check "$SITE""#)),
        ] {
            let mut workflow = workflow();
            let (scope, key) = path.rsplit_once('/').unwrap();
            workflow.pointer_mut(scope).unwrap()[key] = value;
            assert!(
                accepted_suggestions(&workflow.to_string()).is_none_or(|edges| edges.is_empty()),
                "{path}"
            );
        }
    }

    /// A report on an artifact that another job made.
    fn artifact() -> Value {
        json!({"jobs": {
            "build": {
                "steps": [{"id":"save", "uses":"actions/upload-artifact@v4"}],
                "outputs": {"bundle":"${{ steps.save.outputs.artifact-id }}","unused":"other"}
            },
            "report": {
                "needs": "build",
                "steps": [
                    {"uses":"org/action@v1","with":{"name":"${{ needs.build.outputs.bundle }}"}},
                    {"run":"./test \"$BUNDLE\"","env":{"BUNDLE":"${{ needs.build.outputs.bundle }}"}}
                ]
            }
        }})
    }

    fn link(from: &str, to: &str, relation: Relation) -> Link {
        Link {
            from: from.into(),
            to: to.into(),
            relation,
        }
    }

    #[test]
    fn an_artifact_is_linked_by_its_consumed_output_and_is_no_preview() {
        let (graph, suggestions, _) = analyze(&artifact().to_string()).unwrap();
        let output = Relation::Output("bundle".into());
        let links = [output, Relation::Needs].map(|relation| link("build", "report", relation));
        assert_eq!(graph.nodes, ["build", "report"]);
        assert_eq!(graph.links, links);
        assert!(suggestions.is_empty());
    }

    #[test]
    fn an_output_no_step_makes_leaves_only_the_order() {
        for (path, value) in [
            ("/jobs/build/steps/0/id", json!("other")),
            ("/jobs/build/outputs", json!({})),
        ] {
            let mut workflow = artifact();
            *workflow.pointer_mut(path).unwrap() = value;
            let (graph, ..) = analyze(&workflow.to_string()).unwrap();
            assert_eq!(graph.links, [link("build", "report", Relation::Needs)]);
        }
    }

    #[test]
    fn isolated_jobs_and_direct_order_survive_without_output_evidence() {
        let (graph, suggestions, _) = analyze(
            "jobs:\n  isolate: {}\n  test: {needs: [build, lint], if: success()}\n  lint: {}\n  build: {}",
        ).unwrap();
        let links = ["build", "lint"].map(|from| link(from, "test", Relation::Needs));
        assert_eq!(graph.nodes, ["build", "isolate", "lint", "test"]);
        assert_eq!(graph.links, links);
        assert!(suggestions.is_empty());
    }

    #[test]
    fn invalid_graphs_never_return_partial_links() {
        for jobs in [
            "a: {needs: missing}",
            "a: {needs: b}, b: {needs: a}",
            "a: {needs: a}",
            "a: {needs: [b, b]}, b: {}",
            "a: {}, A: {}",
            "a: invalid",
        ] {
            assert!(
                accepted_suggestions(&format!("jobs: {{{jobs}, independent: {{}}}}")).is_none(),
                "{jobs}"
            );
        }
    }

    /// One job that checks the repository out, then runs these.
    fn verify(then: &[Value]) -> Value {
        let first = [
            json!({"run":"npm run before"}),
            json!({"uses":"actions/checkout@v4"}),
        ];
        let steps = [&first, then].concat();
        json!({"jobs": {"verify": {"runs-on": "ubuntu-latest", "steps": steps}}})
    }

    fn build() -> Value {
        json!({"run":"npm run build", "shell":"bash"})
    }

    #[test]
    fn a_command_is_linked_once_between_checkouts_of_the_root() {
        let elsewhere = json!({"uses":"actions/checkout@v4", "with":{"path":"other"}});
        let steps = [
            build(),
            json!({"run":"npm run build"}),
            elsewhere,
            json!({"run":"npm run after"}),
        ];
        let (.., calls) = analyze(&verify(&steps).to_string()).unwrap();
        assert_eq!(calls, [("build".to_owned(), "verify".to_owned())]);
    }

    #[test]
    fn a_command_that_may_not_run_in_the_root_is_not_linked() {
        for (path, key, value) in [
            ("", "defaults", json!({"run":{"working-directory":"app"}})),
            ("/jobs/verify", "defaults", json!({"run":{"shell":"pwsh"}})),
            ("/jobs/verify", "container", json!("image")),
            ("/jobs/verify", "if", json!("success()")),
            ("/jobs/verify/steps/1", "if", json!("success()")),
            ("/jobs/verify/steps/1", "uses", json!("another/action@v4")),
            (
                "/jobs/verify/steps/1",
                "with",
                json!({"repository":"owner/repo"}),
            ),
            ("/jobs/verify/steps/1", "with", json!({"ref":"topic"})),
            ("/jobs/verify/steps/1", "with", json!({"path":"app"})),
            ("/jobs/verify/steps/2", "shell", json!("pwsh")),
            ("/jobs/verify/steps/2", "if", json!("success()")),
            ("/jobs/verify/steps/2", "working-directory", json!("app")),
        ] {
            let mut workflow = verify(&[build()]);
            workflow.pointer_mut(path).unwrap()[key] = value;
            let (.., calls) = analyze(&workflow.to_string()).unwrap();
            assert!(calls.is_empty(), "{path}/{key}");
        }
    }
}
