//! Propose conventions from the committed graph. Never look up or create keys.
use super::{Report, bound};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use substate_client::workflow::{id, split_id};

#[derive(Serialize)]
pub(super) struct Proposal {
    pub(super) node: String,
    pub(super) key: String,
    downstream_count: usize,
    publisher_detected: bool,
}

fn convention(name: &str) -> Option<String> {
    let name = match name.strip_prefix("test:") {
        Some(suffix @ ("unit" | "integration" | "smoke" | "e2e")) => suffix,
        _ => name,
    };
    match name {
        "build" | "lint" | "verify" | "test" | "typecheck" | "unit" | "integration" | "smoke"
        | "e2e" => Some(format!("test/{name}")),
        "preview" => Some("deploy/preview".into()),
        _ => None,
    }
}

pub(super) fn propose(report: &Report) -> Vec<Proposal> {
    if !report.warnings.is_empty() {
        return vec![];
    }
    let mut candidates = BTreeMap::new();
    for (node, keys) in &report.publishers {
        for key in keys {
            // Reserve every observed key, including those with ambiguous ownership.
            candidates
                .entry(key.clone())
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| (keys.len() == 1).then_some((node.as_str(), true)));
        }
    }
    for node in report.graph.ids() {
        if report.publishers.contains_key(node) {
            continue;
        }
        let Some((_, _, name)) = split_id(node) else {
            continue;
        };
        if let Some(key) = convention(&name.to_ascii_lowercase())
            && !matches!(candidates.get(&key), Some(Some((_, true))))
        {
            // Even a disconnected job can compete for the same status.
            candidates
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert(Some((node, false)));
        }
    }
    let mut proposals = Vec::new();
    for (key, node) in candidates {
        let Some((node, publisher_detected)) = node else {
            continue;
        };
        if !publisher_detected
            && key == "deploy/preview"
            && !report
                .suggestions
                .iter()
                .any(|proposal| id("actions", &proposal.workflow, &proposal.edge.producer) == node)
        {
            continue;
        }
        let Some(downstream) = report.graph.downstream(node) else {
            continue;
        };
        if !downstream.is_empty() && crate::watch::validate_key(&key).is_ok() {
            proposals.push(Proposal {
                node: node.into(),
                key,
                downstream_count: downstream.len(),
                publisher_detected,
            });
        }
    }
    proposals.sort_by_key(|p| Reverse((p.publisher_detected, p.downstream_count)));
    proposals.truncate(bound::LIMIT);
    proposals
}

pub(super) fn command(proposals: &[Proposal]) -> Option<String> {
    proposals.first()?;
    let mut text = String::from("Suggested bindings from HEAD (review before watching)");
    for proposal in proposals {
        let Proposal {
            node,
            key,
            downstream_count,
            publisher_detected,
        } = proposal;
        let evidence = if *publisher_detected {
            "set command found"
        } else {
            "proposed key"
        };
        text.push_str(&format!(
            "\n  {node} → {key} ({evidence}, {downstream_count} downstream)"
        ));
    }
    if proposals.iter().any(|p| !p.publisher_detected) {
        text.push_str(
            "\nIf needed, publish the actual result from a registered checkout after each check:",
        );
        for proposal in proposals.iter().filter(|p| !p.publisher_detected) {
            text.push_str(&format!(
                "\n  substate set {} {}",
                proposal.key,
                super::commands::RESULT_ARGS
            ));
        }
    }
    text.push_str("\nRun substate discover --check to read these keys from your workspace.\nsubstate discover");
    for proposal in proposals {
        text.push_str(&format!(" --bind '{}' '{}'", proposal.node, proposal.key));
    }
    text.push_str(" --watch --json");
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::scripts;

    fn package(manifest: &str) -> Vec<Proposal> {
        let mut report = Report::default();
        report
            .graph
            .add("npm", "package.json", scripts::analyze(manifest).unwrap())
            .unwrap();
        propose(&report)
    }

    #[test]
    fn skips_alias_collisions_even_without_links_and_requires_preview_evidence() {
        let proposals = package(
            r#"{"scripts":{
            "UNIT":"run", "test:unit":"check", "preview":"deploy",
            "ci":"npm run test:unit && npm run preview", "lint":"npm run ci"
        }}"#,
        );
        assert!(proposals.is_empty());
        assert!(command(&proposals).is_none());
    }

    #[test]
    fn orders_ties_by_key_and_limits_the_command_to_one_watch() {
        let proposals = package(
            r#"{"scripts":{
            "build":"run", "verify":"run", "lint":"run", "unit":"run",
            "integration":"run", "smoke":"run", "e2e":"run", "typecheck":"run", "test":"run",
            "ci":"npm run verify && npm run lint && npm run build && npm run unit && npm run test && npm run typecheck && npm run integration && npm run smoke && npm run e2e"
        }}"#,
        );
        assert_eq!(proposals.len(), bound::LIMIT);
        assert_eq!(proposals[0].key, "test/build");
        assert_eq!(
            command(&proposals).unwrap().matches("--bind ").count(),
            bound::LIMIT
        );
    }
}
