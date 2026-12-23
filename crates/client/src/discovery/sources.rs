//! Local evidence for a review, never proof that a job ran. Only retain
//! locations, recognized kinds and resolved keys, never arguments or values.
mod loops;
mod ops;

use super::{commands, scan::git_bounded};
use crate::watch::validate_key;
use serde::Serialize;
use std::{io, path::Path};

#[derive(Clone, Serialize, Debug, Eq, PartialEq)]
pub(super) struct Candidate {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) kind: String,
    pub(super) key: Option<String>,
}

fn sensitive(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    ["secret", "credential", "token", "password", "private"]
        .iter()
        .any(|name| lower.contains(name))
}

fn eligible(path: &str) -> bool {
    if path.len() > 256
        || !path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
    {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    !sensitive(&lower)
        && !lower.contains("fixture")
        && !lower.contains("vendor/")
        && !lower
            .split('/')
            .any(|part| part.starts_with('.') || matches!(part, "test" | "tests"))
        && ((path.ends_with(".sh") && !path.ends_with("_test.sh"))
            || matches!(
                path.rsplit('/').next(),
                Some("service.yaml" | "deployment.yaml" | "service.yml" | "deployment.yml")
            ))
}

fn inspect(path: &str, body: &str, result: &mut Vec<Candidate>) {
    // A script that sends statuses: to a signed webhook, or as an integration source.
    let publisher = path.ends_with(".sh")
        && (body.contains("SUBSTATE_WEBHOOK_URL") || body.contains("/v1/state/write"));
    for (index, raw) in body.lines().enumerate() {
        let line = raw.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let mut add = |kind: &str, key: Option<String>| {
            result.push(Candidate {
                path: path.into(),
                line: index + 1,
                kind: kind.into(),
                key,
            });
        };
        if !path.ends_with(".sh") {
            if let Some(key) = line
                .strip_prefix("- {name: SUBSTATE_SERVING_KEY, value: ")
                .and_then(|s| s.strip_suffix('}'))
                && key.starts_with("deploy/")
                && validate_key(key).is_ok()
            {
                add("serving", Some(key.into()));
            }
            continue;
        }
        if publisher && line.starts_with("--data ") && line.contains("${SUBSTATE_WEBHOOK_URL") {
            add("webhook", None);
        } else if publisher && line.contains("/v1/state/write\"") {
            add("source", None);
        } else if publisher && line.contains("status \"land/$") {
            add("landing", None);
        } else if publisher && line.starts_with("status \"deploy/$") {
            add("deployment", None);
        } else if let Some(args) = line
            .strip_prefix("ops/say.sh state ")
            .or_else(|| line.strip_prefix("status ").filter(|_| publisher))
        {
            let key = args
                .split_ascii_whitespace()
                .next()
                .filter(|s| validate_key(s).is_ok());
            add("status", key.map(String::from));
        } else if let Some(args) = line.strip_prefix("ops/say.sh ").or_else(|| {
            line.split_once(" ops/say.sh ")
                .filter(|(prefix, _)| prefix.starts_with("ZIRC_"))
                .map(|(_, args)| args)
        }) {
            if args.starts_with("\"$channel\" landing ") {
                add("landing", None);
            } else if args.starts_with("\"$(agents)\" deploy ") {
                add("deployment", None);
            }
        } else if line.contains("substate set ") {
            for key in commands::inspect(line).keys {
                add("status", Some(key));
            }
        }
    }
}

pub(super) fn scan(root: &Path, revision: &str) -> io::Result<Vec<Candidate>> {
    let unavailable =
        || io::Error::other("cannot inspect committed publisher sources within limits");
    if !substate_protocol::is_object_id(revision) {
        return Err(unavailable());
    }
    let tree = git_bounded(root, &["ls-tree", "-rlz", revision], 4 * 1024 * 1024)
        .ok_or_else(unavailable)?;
    let mut result = Vec::new();
    // Retain only the three bounded blobs needed for cross-file evidence.
    let (mut land, mut lib, mut say) = (String::new(), String::new(), String::new());
    let mut generated = Vec::new();
    let mut budget = 8 * 1024 * 1024_usize;
    let mut files = 0;
    for entry in tree.split_terminator('\0') {
        let (header, path) = entry.split_once('\t').ok_or_else(unavailable)?;
        if !eligible(path) {
            continue;
        }
        let mut fields = header.split_ascii_whitespace();
        if !matches!(fields.next(), Some("100644" | "100755")) || fields.next() != Some("blob") {
            continue;
        }
        let id = fields
            .next()
            .filter(|id| substate_protocol::is_object_id(id))
            .ok_or_else(unavailable)?;
        let size = fields
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(unavailable)?;
        if size > 512 * 1024 {
            continue;
        }
        files += 1;
        if files > 512 {
            return Err(unavailable());
        }
        budget = budget.checked_sub(size).ok_or_else(unavailable)?;
        let body =
            git_bounded(root, &["cat-file", "blob", id], size as u64).ok_or_else(unavailable)?;
        inspect(path, &body, &mut result);
        if path.ends_with(".sh") {
            generated.extend(resolved(path, "status", loops::resolve(&body)));
        }
        match path {
            "ops/land.sh" => land = body,
            "ops/lib.sh" => lib = body,
            "ops/say.sh" => say = body,
            _ => (),
        }
        if result.len() + generated.len() > 128 {
            return Err(unavailable());
        }
    }
    // Prefer direct evidence for duplicate keys and for limited dashboard slots.
    result.extend(resolved("ops/land.sh", "status", ops::outages(&land, &say)));
    result.extend(generated);
    result.extend(resolved(
        "ops/lib.sh",
        "deployment",
        ops::deployments(&lib, &say),
    ));
    if result.len() > 128 {
        return Err(unavailable());
    }
    Ok(result)
}

fn resolved<'a>(
    path: &'a str,
    kind: &'a str,
    rows: Vec<(usize, String)>,
) -> impl Iterator<Item = Candidate> + 'a {
    rows.into_iter()
        .filter(|(_, key)| !sensitive(key) && validate_key(key).is_ok())
        .map(move |(line, key)| Candidate {
            path: path.into(),
            line,
            kind: kind.into(),
            key: Some(key),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_literal_keys_and_locations() {
        let mut found = Vec::new();
        inspect(
            "ci/run.sh",
            "# substate set x ok\nsubstate set ci passed\nops/say.sh state \"$branch\" broken",
            &mut found,
        );
        inspect(
            "deploy/service.yaml",
            "- {name: SUBSTATE_SERVING_KEY, value: deploy/web}\n- {name: SUBSTATE_SERVING_KEY, value: deploy/$app}",
            &mut found,
        );
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].line, 2);
        assert_eq!(found[0].key.as_deref(), Some("ci"));
        assert!(found[1].key.is_none());
        assert_eq!(found[2].key.as_deref(), Some("deploy/web"));
    }

    #[test]
    fn a_script_that_writes_as_a_source_publishes_its_statuses() {
        let mut found = Vec::new();
        inspect(
            "ops/say.sh",
            "    \"$base/v1/state/write\" >/dev/null && return 0\nstatus \"deploy/$app\" \"$how\"\nstatus master ok",
            &mut found,
        );
        let kinds: Vec<_> = found.iter().map(|c| (c.line, c.kind.as_str())).collect();
        assert_eq!(kinds, [(1, "source"), (2, "deployment"), (3, "status")]);
        assert_eq!(found[2].key.as_deref(), Some("master"));
    }

    #[test]
    fn finds_landing_and_deploy_lines_with_or_without_settings() {
        let mut found = Vec::new();
        inspect(
            "ops/land.sh",
            "ops/say.sh \"$channel\" landing \"$1\"\nZIRC_STATE=passed ops/say.sh \"$(agents)\" deploy \"x\"\nX=1 ops/say.sh \"$channel\" landing \"y\"",
            &mut found,
        );
        let kinds: Vec<_> = found.iter().map(|c| (c.line, c.kind.as_str())).collect();
        assert_eq!(kinds, [(1, "landing"), (2, "deployment")]);
    }

    #[test]
    fn skips_sensitive_and_unrelated_paths() {
        for path in [
            "ci/secrets.sh",
            "deploy/password/service.yaml",
            "ci/run_test.sh",
            "test/run.sh",
            ".env",
            "README.md",
            "ci/bad\nname.sh",
        ] {
            assert!(!eligible(path));
        }
        assert!(eligible("ops/land.sh"));
    }
}
