//! Recognize ops scripts written as this monorepo's are: the committed app
//! table in ops/lib.sh with its deploy publisher in ops/say.sh, and the outage
//! helpers in ops/land.sh. This describes possible reports only. No shell is
//! evaluated.
use super::validate_key;
use std::collections::BTreeSet;

const SEND: &str = r#"ZIRC_STATE=passed ZIRC_DEPLOYED=$(printf '%s\n' $1 | paste -sd ' ' -) ops/say.sh "$(agents)" deploy "#;
const LOOP: &str = "for app in ${ZIRC_DEPLOYED:-${ZIRC_DEPLOY_FAILED:-}}; do";
/// ops/say.sh's write, as Substate's `ci` source, of what `status` was given.
const WRITE: &str = r#""$base/v1/state/write" "#;

fn wired(lib: &str, say: &str) -> bool {
    if !lib.lines().any(|line| line.trim_start().starts_with(SEND)) {
        return false;
    }
    let mut lines = say.lines().map(str::trim);
    lines.any(|line| line == "status() {")
        && lines.any(|line| line.starts_with(WRITE))
        && lines.any(|line| line == "deploy)")
        && lines.any(|line| line == LOOP)
        && lines
            .next()
            .is_some_and(|line| line.starts_with(r#"status "deploy/$app" "$how" "#))
        && lines.next() == Some("done")
}

fn app(row: &str) -> Option<&str> {
    let fields = row.split_ascii_whitespace().collect::<Vec<_>>();
    let [
        name,
        _,
        "web" | "system",
        _,
        _,
        _,
        manifest,
        _,
        "client" | "server",
        "land" | "e2e",
    ] = fields.as_slice()
    else {
        return None;
    };
    let literal = row
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b" -./_\t".contains(&b));
    (literal
        && manifest.starts_with("deploy/")
        && manifest.ends_with("/kustomization.yaml")
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    .then_some(*name)
}

pub(super) fn deployments(lib: &str, say: &str) -> Vec<(usize, String)> {
    if !wired(lib, say) {
        return vec![];
    }
    let mut assignments = lib.lines().enumerate().filter(|(_, l)| {
        l.trim_start().starts_with("APPS=") || l.trim_start().starts_with("APPS+=")
    });
    let Some((start, "APPS=\"")) = assignments.next() else {
        return vec![];
    };
    if assignments.next().is_some() {
        return vec![];
    }
    let mut seen = BTreeSet::new();
    let mut reports = vec![];
    for (index, line) in lib.lines().enumerate().skip(start + 1) {
        if line == "\"" {
            return reports;
        }
        let Some(name) = app(line) else {
            return vec![];
        };
        let key = format!("deploy/{name}");
        if !seen.insert(name) || validate_key(&key).is_err() {
            return vec![];
        }
        reports.push((index + 1, key));
    }
    vec![]
}

// Only take a literal first argument from a helper that forwards it as the
// status key. Never interpret the diagnostic text or expand the environment.
pub(super) fn outages(land: &str, say: &str) -> Vec<(usize, String)> {
    let mut publisher = say.lines().map(str::trim);
    if !publisher.any(|line| line.starts_with(WRITE))
        || !publisher.any(|line| line == r#"if [ "${1:-}" = state ]; then"#)
        || !publisher.any(|line| line.starts_with(r#"status "$2" "$3" "#))
    {
        return vec![];
    }
    let mut rows = vec![];
    for (name, state) in [("say_outage", "broken"), ("mend_outage", "ok")] {
        let header = format!("{name}() {{");
        let definitions = land.lines().filter(|line| *line == header);
        if definitions.count() != 1 {
            continue;
        }
        let Some(body) = land
            .split_once(&header)
            .and_then(|(_, rest)| rest.split_once("\n}").map(|pair| pair.0))
        else {
            continue;
        };
        let call = format!(r#"ops/say.sh state "$1" {state} "$2" || true"#);
        if body.lines().last().map(str::trim) != Some(call.as_str())
            || body.contains("shift")
            || body.contains("set --")
        {
            continue;
        }
        for (i, line) in land.lines().enumerate() {
            let mut args = line.split_ascii_whitespace();
            if args.next() == Some(name)
                && let Some(key) = args.next()
                && validate_key(key).is_ok()
                && args.next().is_some()
            {
                rows.push((i + 1, key.to_owned()));
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: &str =
        "api-v2 ops system api app image deploy/ops/kustomization.yaml ops server land";
    const SAY: &str = r#"status() {
    "$base/v1/state/write" >/dev/null && return 0
}
deploy)
    for app in ${ZIRC_DEPLOYED:-${ZIRC_DEPLOY_FAILED:-}}; do
        status "deploy/$app" "$how" "$3"
    done"#;

    #[test]
    fn requires_both_ends_of_the_deployment_publisher() {
        let lib = format!("APPS=\"\n{ROW}\n\"\n{SEND}message");
        assert_eq!(deployments(&lib, SAY), [(2, "deploy/api-v2".into())]);
        assert!(deployments(&lib.replace(SEND, ""), SAY).is_empty());
        for token in ["/v1/state/write", LOOP, "deploy/$app", "done"] {
            assert!(deployments(&lib, &SAY.replace(token, "changed")).is_empty());
        }
    }

    #[test]
    fn ambiguous_tables_never_return_partial_results() {
        for extra in ["$var", "one two", ROW, "APPS+=x", "api/edge", "$(id)"] {
            let lib = format!("{SEND}message\nAPPS=\"\n{ROW}\n{extra}\n\"");
            assert!(deployments(&lib, SAY).is_empty());
        }
        for name in ["$var", "api/edge", "$(id)", "../other"] {
            assert!(app(&ROW.replace("api-v2", name)).is_none());
        }
        assert!(deployments(&format!("{SEND}message\nAPPS=\"\n{ROW}"), SAY).is_empty());
    }

    #[test]
    fn outage_evidence_requires_a_literal_call_and_unchanged_forwarding() {
        let say = format!(
            "{SAY}\n{}",
            r#"if [ "${1:-}" = state ]; then
    status "$2" "$3" "$4"
fi"#
        );
        let land = r#"say_outage() {
    ops/say.sh state "$1" broken "$2" || true
}
say_outage ci "details"
say_outage "$other" "details""#;
        assert_eq!(outages(land, &say), [(4, "ci".into())]);
        for replacement in ["# ops/", "shift\n    ops/", "set -- other\n    ops/"] {
            assert!(outages(&land.replace("ops/", replacement), &say).is_empty());
        }
        assert!(outages(land, SAY).is_empty());
        assert!(outages(&land.replace("say_outage()", "# say_outage()"), &say).is_empty());
    }
}
