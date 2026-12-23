//! Expand only complete, stand-alone publisher loops. Unknown surrounding shell
//! syntax could turn a convincing example into quoted text or a here-document.
use super::{commands, sensitive};

const MAX_KEYS: usize = 32;

pub(super) fn resolve(body: &str) -> Vec<(usize, String)> {
    parse(body).unwrap_or_default()
}

fn parse(body: &str) -> Option<Vec<(usize, String)>> {
    let mut lines = body
        .lines()
        .map(|line| line.trim_matches([' ', '\t']))
        .enumerate();
    let mut found = Vec::new();
    while let Some((_, header)) = lines.next() {
        if header.is_empty() || header.starts_with('#') || matches!(header, "set -eu" | "set -e") {
            continue;
        }
        let (var, values) = header
            .strip_prefix("for ")?
            .strip_suffix("; do")?
            .split_once(" in ")?;
        if !var.starts_with(|c: char| c.is_ascii_alphabetic())
            || !var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || matches!(
                var,
                "RANDOM" | "SECONDS" | "LINENO" | "BASHPID" | "EPOCHSECONDS" | "EPOCHREALTIME"
            )
            || sensitive(var)
            || values.trim().is_empty()
        {
            return None;
        }
        let (index, publisher) = lines.next()?;
        let (template, status) = publisher
            .strip_prefix("substate set \"")?
            .split_once("\" ")?;
        let (prefix, expansion) = template.rsplit_once('/')?;
        if lines.next()?.1 != "done"
            || (expansion != format!("${var}") && expansion != format!("${{{var}}}"))
            || sensitive(prefix)
            || !status
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return None;
        }
        for value in values.split([' ', '\t']).filter(|v| !v.is_empty()) {
            if found.len() >= MAX_KEYS
                || value.len() > 64
                || value.contains('/')
                || sensitive(value)
            {
                return None;
            }
            let key = format!("{prefix}/{value}");
            // A publisher as `substate set` takes it, which checks the key.
            if commands::inspect(&format!("substate set {key} {status}"))
                .keys
                .is_empty()
            {
                return None;
            }
            found.push((index + 1, key));
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_the_key_and_publisher_line() {
        let body = r#"#!/bin/sh
set -eu
for app in web api-v2; do
    substate set "deploy/$app" ready
done

for job in lint; do
    substate set "checks/${job}" passed
done"#;
        assert_eq!(
            resolve(body),
            [
                (4, "deploy/web".into()),
                (4, "deploy/api-v2".into()),
                (8, "checks/lint".into()),
            ]
        );
    }

    #[test]
    fn skips_ambiguous_sensitive_and_excessive_expansions() {
        let body = "for app in web api; do\nsubstate set \"deploy/$app\" ready\ndone";
        for bad in ["$apps", "$(apps)", "a*", "secret", "a/b", "api; exit"] {
            assert!(resolve(&body.replace("api", bad)).is_empty());
        }
        for invalid in [
            format!("cat <<END\n{body}\nEND"),
            body.replace("web api", &"web ".repeat(MAX_KEYS + 1)),
            body.replace("$app", "$other"),
            body.replace("deploy", "Deploy"),
            body.replace("substate", "app=web\nsubstate"),
            body.replace("ready", "ready && echo dangerous"),
            body.replace("done", ""),
        ] {
            assert!(resolve(&invalid).is_empty());
        }
    }
}
