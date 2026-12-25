//! Opt-in only. Bazel evaluates workspace code, including local edits.
//! Load local targets once and traverse backwards without querying external
//! dependencies. The result is conservative across select() branches.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use substate_client::workflow::{Fragment, Graph, Relation, id};

const MAX_BYTES: u64 = 32 * 1024 * 1024;
const INVALID: &str = "invalid Bazel query output";

#[derive(Serialize)]
pub(super) struct Impact {
    pub graph: Graph,
    pub file: String,
    pub tests: Vec<String>,
}

pub(super) fn query(root: &Path, file: &str) -> io::Result<Impact> {
    if !valid_path(file) {
        return Err(io::Error::other(
            "expected a simple repository-relative file path",
        ));
    }
    let mut cmd = Command::new("bazel");
    cmd.current_dir(root).env_clear();
    for var in ["HOME", "PATH", "USER", "TMPDIR", "JAVA_HOME"] {
        if let Some(value) = std::env::var_os(var) {
            cmd.env(var, value);
        }
    }
    // Never interpolate a path into the query or echo raw Bazel diagnostics.
    let mut child = cmd
        .args([
            "query",
            "--lockfile_mode=error",
            "--consistent_labels",
            "--output=streamed_jsonproto",
            "--noimplicit_deps",
            "--notool_deps",
            "//...:*",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| io::Error::other("could not launch bazel from PATH"))?;
    let mut bytes = vec![];
    let result = child
        .stdout
        .take()
        .expect("piped")
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes);
    if result.is_err() || bytes.len() as u64 > MAX_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("could not read Bazel graph within 32 MiB"));
    }
    if !child.wait()?.success() {
        return Err(io::Error::other(
            "Bazel query failed. Check bazel query '//...:*' in the checkout",
        ));
    }
    parse(file, &bytes)
}

fn valid_path(path: &str) -> bool {
    path.len() <= 256
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"@._-".contains(&c))
        })
}

// Within a qualified Bazel label the only colon separates package and
// target. Use it to encode slashes in target names, keeping graph IDs safe.
fn parts(label: &str) -> (String, String) {
    let (pkg, name) = label
        .trim_start_matches("//")
        .split_once(':')
        .expect("canonical Bazel label");
    let path = if pkg.is_empty() {
        "BUILD".to_owned()
    } else {
        format!("{pkg}/BUILD")
    };
    (path, name.replace('/', ":"))
}

pub(super) fn node(label: &str) -> String {
    let (path, name) = parts(label);
    id("bazel", &path, &name)
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Entry {
    #[serde(rename = "SOURCE_FILE")]
    Source {
        #[serde(rename = "sourceFile")]
        source: Source,
    },
    #[serde(rename = "GENERATED_FILE")]
    Generated {
        #[serde(rename = "generatedFile")]
        generated: Generated,
    },
    #[serde(rename = "RULE")]
    Rule { rule: Rule },
}

#[derive(Deserialize)]
struct Source {
    name: String,
}

#[derive(Deserialize)]
struct Generated {
    name: String,
    #[serde(rename = "generatingRule")]
    producer: String,
}

#[derive(Deserialize)]
struct Rule {
    name: String,
    #[serde(rename = "ruleClass")]
    kind: String,
    #[serde(default, rename = "ruleInput")]
    inputs: Vec<String>,
    #[serde(default, rename = "attribute")]
    attributes: Vec<Attribute>,
}

#[derive(Deserialize)]
struct Attribute {
    name: String,
    #[serde(default, rename = "stringListValue")]
    values: Vec<String>,
}

fn local(name: &str) -> Option<&str> {
    let label = name.strip_prefix("@@").unwrap_or(name);
    let (package, target) = label.strip_prefix("//")?.split_once(':')?;
    (!package.starts_with('/') && !target.is_empty() && !target.contains(':')).then_some(label)
}

#[derive(Default)]
struct Index {
    source: Option<String>,
    dependents: BTreeMap<String, BTreeSet<String>>,
    tests: BTreeSet<String>,
}

impl Index {
    fn insert(&mut self, file: &str, item: Entry) -> io::Result<()> {
        let (name, inputs, test) = match item {
            Entry::Source { source } => {
                if let Some(label) = local(&source.name)
                    && label[2..].replace(':', "/").trim_start_matches('/') == file
                    && self.source.replace(label.to_owned()).is_some()
                {
                    return Err(io::Error::other("ambiguous Bazel source"));
                }
                return Ok(());
            }
            Entry::Generated { generated } => (generated.name, vec![generated.producer], false),
            Entry::Rule { rule } => {
                let manual = rule
                    .attributes
                    .iter()
                    .any(|a| a.name == "tags" && a.values.iter().any(|tag| tag == "manual"));
                (
                    rule.name,
                    rule.inputs,
                    rule.kind.ends_with("_test") && !manual,
                )
            }
        };
        let Some(label) = local(&name) else {
            return Err(io::Error::other(INVALID));
        };
        if test {
            self.tests.insert(label.to_owned());
        }
        for input in inputs {
            if let Some(dep) = local(&input) {
                self.dependents
                    .entry(dep.to_owned())
                    .or_default()
                    .insert(label.to_owned());
            }
        }
        Ok(())
    }

    fn impact(self, file: &str) -> io::Result<Impact> {
        let source = self
            .source
            .ok_or_else(|| io::Error::other("file is not a Bazel source in this checkout"))?;
        let mut pending = vec![&source];
        let mut seen = BTreeSet::new();
        let mut packages = BTreeMap::<String, Fragment>::new();
        let mut links = vec![];
        while let Some(label) = pending.pop() {
            if !seen.insert(label) {
                continue;
            }
            let (path, name) = parts(label);
            packages.entry(path).or_default().nodes.push(name);
            if let Some(next) = self.dependents.get(label) {
                for consumer in next {
                    if links.len() == 512 {
                        return Err(io::Error::other("Bazel impact exceeds 512 links"));
                    }
                    pending.push(consumer);
                    links.push((label, consumer));
                }
            }
        }
        let mut graph = Graph::default();
        for (path, fragment) in packages {
            graph
                .add("bazel", &path, fragment)
                .map_err(io::Error::other)?;
        }
        for (from, to) in links {
            graph
                .connect(&node(from), &node(to), Relation::Needs)
                .map_err(io::Error::other)?;
        }
        let tests = seen
            .into_iter()
            .filter(|label| self.tests.contains(*label))
            .cloned()
            .collect();
        Ok(Impact {
            graph,
            file: file.into(),
            tests,
        })
    }
}

fn parse(file: &str, bytes: &[u8]) -> io::Result<Impact> {
    let mut index = Index::default();
    for line in bytes.split(|&v| v == b'\n').filter(|line| !line.is_empty()) {
        let entry = serde_json::from_slice(line).map_err(|_| io::Error::other(INVALID))?;
        index.insert(file, entry)?;
    }
    index.impact(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: &str = r#"{"type":"SOURCE_FILE","sourceFile":{"name":"@@//lib:src/lib.rs","location":"PRIVATE"}}
{"type":"RULE","rule":{"name":"//lib:generate","ruleClass":"genrule","ruleInput":["//lib:src/lib.rs","@@dep//:external"]}}
{"type":"GENERATED_FILE","generatedFile":{"name":"//lib:out","generatingRule":"//lib:generate"}}
{"type":"RULE","rule":{"name":"//:verify","ruleClass":"sh_test","ruleInput":["//lib:out","//lib:out"]}}
{"type":"RULE","rule":{"name":"//lib:slow","ruleClass":"rust_test","ruleInput":["//lib:src/lib.rs"],"attribute":[{"name":"tags","stringListValue":["manual"]}]}}
{"type":"RULE","rule":{"name":"//lib:unrelated","ruleClass":"rust_test"}}"#;

    #[test]
    fn follows_generator_and_cross_package_edges_and_skips_manual_tests() {
        let impact = parse("lib/src/lib.rs", OUTPUT.as_bytes()).unwrap();
        assert_eq!(impact.tests, ["//:verify"]);
        assert_eq!(node("//:verify"), "bazel/BUILD#verify");
        assert_eq!(
            impact.graph.upstream("bazel/BUILD#verify").unwrap(),
            [
                "bazel/lib/BUILD#generate",
                "bazel/lib/BUILD#out",
                "bazel/lib/BUILD#src:lib.rs"
            ]
        );
        assert_eq!(impact.graph.ids().count(), 5);
        assert_eq!(impact.graph.links().count(), 4);
        assert!(!serde_json::to_string(&impact).unwrap().contains("PRIVATE"));
    }

    #[test]
    fn rejects_bad_paths() {
        for path in [
            "",
            "/src/file",
            "../file",
            "x//file",
            "./file",
            "file\n",
            "foo:bar",
            "a && b",
        ] {
            assert!(!valid_path(path));
        }
    }

    #[test]
    fn rejects_another_files_incomplete_or_cyclic_evidence() {
        let truncated = format!("{OUTPUT}\ntruncated");
        let repeated = OUTPUT.repeat(2).replace("}{", "}\n{");
        let cyclic = OUTPUT.replace("@@dep//:external", "//lib:out");
        for (path, output) in [
            ("wrong.rs", OUTPUT),
            ("lib/src/lib.rs", &truncated),
            ("lib/src/lib.rs", &repeated),
            ("lib/src/lib.rs", &cyclic),
        ] {
            assert!(parse(path, output.as_bytes()).is_err());
        }
    }
}
