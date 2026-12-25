//! Project declared package scripts and direct literal invocations only.
//! Never run a package manager or copy script bodies into the graph.
use super::parse;
use std::collections::BTreeSet;
use substate_client::workflow::{Fragment, Link, Relation};

pub(super) fn identifier(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}

#[cfg(test)]
fn calls(command: &str) -> Vec<String> {
    super::commands::inspect(command).calls
}

#[cfg(test)]
pub(super) fn analyze(text: &str) -> Option<Fragment> {
    scan(text, |_, _| {})
}

pub(super) fn scan(text: &str, mut publish: impl FnMut(&str, String)) -> Option<Fragment> {
    let manifest = parse::json(text)?;
    let Some(scripts) = manifest.as_object()?.get("scripts") else {
        return Some(Fragment::default());
    };
    let scripts = scripts.as_object()?;
    let mut names = BTreeSet::new();
    let mut links = BTreeSet::new();
    for (caller, command) in scripts {
        if !identifier(caller) || !names.insert(caller.to_ascii_lowercase()) {
            return None;
        }
        let commands = super::commands::inspect(command.as_str()?);
        for key in commands.keys {
            publish(caller, key);
        }
        for called in commands.calls {
            // A package manager may also resolve external commands. Only
            // claim an edge to a script explicitly declared in this file.
            if scripts.contains_key(&called) {
                links.insert(Link {
                    from: called,
                    to: caller.clone(),
                    relation: Relation::Invokes,
                });
            }
        }
    }
    Some(Fragment {
        nodes: scripts.keys().cloned().collect(),
        links: links.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_only_declared_calls_and_script_names() {
        let graph = analyze(
            r#"{
            "name": "PRIVATE_PACKAGE",
            "scripts": {
                "ci": "npm run test:unit && pnpm run build && yarn run test:unit",
                "test:unit": "node PRIVATE_SCRIPT",
                "build": "yarn run missing",
                "prebuild": "echo PRIVATE_TEXT",
                "orphan": "npm run $TASK"
            }
        }"#,
        )
        .unwrap();
        assert_eq!(graph.nodes.len(), 5);
        assert!(graph.nodes.contains(&"orphan".to_owned()));
        assert!(!format!("{graph:?}").contains("PRIVATE"));
        assert_eq!(graph.links.len(), 2);
        for name in ["test:unit", "build"] {
            assert!(graph.links.contains(&Link {
                from: name.to_owned(),
                to: "ci".to_owned(),
                relation: Relation::Invokes,
            }));
        }
    }

    #[test]
    fn accepts_simple_sequences() {
        let command = "node check.js && npm run test:unit &&pnpm run lint&& yarn run e2e\n";
        assert_eq!(calls(command), ["test:unit", "lint", "e2e"]);
    }

    #[test]
    fn leaves_cycles_to_the_graph() {
        let graph = analyze(r#"{"scripts":{"a":"npm run b","b":"npm run a"}}"#).unwrap();
        assert_eq!(graph.links.len(), 2);
    }

    #[test]
    fn a_package_without_scripts_has_no_nodes() {
        assert!(analyze("{}").unwrap().nodes.is_empty());
    }

    #[test]
    fn ignores_dynamic_or_indirect_commands() {
        for command in [
            "npm run $TASK",
            "npm run 'test'",
            "npm run --silent lint",
            "pnpm run lint --fix",
            "npm run lint || npm run build",
            "echo 'x && npm run lint && y'",
            "npm test",
            "yarn test",
            "npm run test # && npm run build",
            "npm run test; npm run build",
            "npm run test &&",
            "cd sub && npm run lint",
            "x\nnpm run lint",
            "echo npm run lint",
            "npm run test && echo $SECRET",
        ] {
            assert!(calls(command).is_empty(), "{command}");
        }
    }

    #[test]
    fn rejects_ambiguous_documents_and_unsafe_names() {
        for input in [
            r#"{"scripts":{},"scr\u0069pts":{}}"#,
            r#"{"scripts":{"test":"a","te\u0073t":"b"}}"#,
            r#"{"scripts":{"test":"a","TEST":"b"}}"#,
            r#"{"other":{"x":1,"x":2},"scripts":{}}"#,
            r#"{"scripts":{"--flag":"a"}}"#,
            r#"{"scripts":{"bad\nname":"x"}}"#,
            r#"{"scripts":{"path/name":"x"}}"#,
            r#"{"scripts":{"run":false}}"#,
            r#"{"scripts":null}"#,
            "[]",
            "{}{}",
            "",
        ] {
            assert!(analyze(input).is_none());
        }
    }
}
