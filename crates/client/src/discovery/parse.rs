//! Read a single workflow as data. Keep parser errors private because they
//! can quote repository contents, including credentials.
use serde::de::IgnoredAny;
use serde_json::Value;
use substate_protocol::state::value::strict;

/// How deeply a manifest or workflow may nest, checked while reading.
const DEPTH: usize = 24;

pub(super) fn json(text: &str) -> Option<Value> {
    if text.len() as u64 > super::MAX_BYTES {
        return None;
    }
    let mut de = serde_json::Deserializer::from_str(text);
    let root = strict(&mut de, DEPTH).ok()?;
    de.end().ok()?;
    Some(root)
}

pub(super) fn workflow(text: &str) -> Option<Value> {
    if text.len() as u64 > super::MAX_BYTES {
        return None;
    }
    // Norway resolves anchors, aliases and built-in tags before visiting a
    // value. Probe the same syntax with their indicators replaced by '@',
    // which YAML reserves at node starts but permits inside scalar text.
    // Never use the substituted data for discovery.
    if text.contains(['&', '*', '!']) {
        let probe = text.replace(['&', '*', '!'], "@");
        serde_norway::from_str::<IgnoredAny>(&probe).ok()?;
    }
    let root = strict(serde_norway::Deserializer::from_str(text), DEPTH).ok()?;
    // Norway hands a merge key over as an ordinary one. Never follow one.
    if merges(&root) {
        return None;
    }
    root.get("jobs")?.as_object()?;
    Some(root)
}

fn merges(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.contains_key("<<") || fields.values().any(merges),
        Value::Array(items) => items.iter().any(merges),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_literals_including_shell_and_expression_syntax() {
        let text = r#"---
on:
  push:
    paths: ['**/*.rs', '!vendor/**']
jobs:
  ci:
    runs-on: ubuntu-latest
    if: ${{ !cancelled() && github.ref != 'main' }}
    steps:
      - run: |
          echo '&anchor *alias !!tag'
          test -f ok && echo "ready"
      - uses: actions/checkout@v4
        with: {ref: '010', fetch-depth: 2}
"#;
        let root = workflow(text).unwrap();
        assert_eq!(root["on"]["push"]["paths"][0], "**/*.rs");
        let steps = &root["jobs"]["ci"]["steps"];
        assert_eq!(
            steps[0]["run"],
            "echo '&anchor *alias !!tag'\ntest -f ok && echo \"ready\"\n"
        );
        assert_eq!(steps[1]["with"]["ref"], "010");
        assert_eq!(steps[1]["with"]["fetch-depth"], 2);
    }

    #[test]
    fn rejects_yaml_indirection_and_ambiguous_documents() {
        for input in [
            "jobs: &jobs {ci: {}}",
            "jobs: {ci: &job {}, other: *job}",
            "jobs: {ci: {steps: [*missing]}}",
            "jobs: !!map {ci: {}}",
            "jobs: {ci: {name: !!str test}}",
            "jobs: {ci: !custom {}}",
            "jobs: {ci: {<<: {name: merged}}}",
            "jobs: {ci: {name: a, 'name': b}}",
            "jobs: {}\n---\njobs: {}",
            "jobs: []",
            "jobs: {ci: [",
        ] {
            assert!(workflow(input).is_none(), "{input}");
        }
    }

    #[test]
    fn limits_size_and_depth_before_building_the_tree() {
        let nested = format!("jobs: {{ci: {}0{}}}", "[".repeat(200), "]".repeat(200));
        assert!(workflow(&nested).is_none());
        let large = format!(
            "jobs: {{}} #{}",
            "a".repeat(super::super::MAX_BYTES as usize)
        );
        assert!(workflow(&large).is_none());
    }
}
