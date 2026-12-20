//! Check proposed reports against a fresh scan. A proposal grants no authority.
use super::sources::Candidate;
use std::io;
pub(super) use substate_protocol::dashboard::{Plan, Report};

pub(super) fn validate(plan: &Plan, revision: &str, candidates: &[Candidate]) -> io::Result<()> {
    plan.validate().map_err(io::Error::other)?;
    if plan.revision != revision {
        return Err(io::Error::other("proposal is stale. Run discovery again"));
    }
    for report in &plan.reports {
        if !candidates.iter().any(|source| {
            source.path == report.path
                && source.line == report.line
                && source.key.as_deref() == Some(report.key.as_str())
        }) {
            return Err(io::Error::other(
                "no matching publisher evidence at the proposed path and line",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789012345678901234567890123456789";

    fn report() -> Report {
        Report {
            path: "ci/release.sh".into(),
            line: 42,
            key: "deploy/web".into(),
            label: "Web deployment".into(),
        }
    }

    fn proposal() -> (Plan, Candidate) {
        let row = report();
        let source = Candidate {
            path: row.path.clone(),
            line: row.line,
            key: Some(row.key.clone()),
            kind: "status".into(),
        };
        (
            Plan {
                version: 1,
                revision: HEAD.into(),
                reports: vec![row],
            },
            source,
        )
    }

    #[test]
    fn exact_current_evidence_only() {
        let (plan, mut source) = proposal();
        let check = |candidate: &Candidate| validate(&plan, HEAD, std::slice::from_ref(candidate));
        check(&source).unwrap();
        assert!(validate(&plan, "old", std::slice::from_ref(&source)).is_err());
        source.line += 1;
        assert!(check(&source).is_err());
        source.line -= 1;
        source.path = "other.sh".into();
        assert!(check(&source).is_err());
        source.path = report().path;
        source.key = Some("deploy/api".into());
        assert!(check(&source).is_err());
        source.key = None;
        assert!(check(&source).is_err());
    }

    #[test]
    fn reject_invalid_even_when_a_source_matches() {
        let (mut plan, source) = proposal();
        let mut sources = [source];
        for label in ["", "label\nline", "deploy\u{202e}web", &"x".repeat(121)] {
            plan.reports[0].label = label.into();
            assert!(validate(&plan, HEAD, &sources).is_err());
        }
        plan.reports = vec![report(), report()];
        assert!(validate(&plan, HEAD, &sources).is_err());
        plan.reports.clear();
        assert!(validate(&plan, HEAD, &sources).is_err());
        plan.reports.push(report());
        plan.version = 2;
        assert!(validate(&plan, HEAD, &sources).is_err());
        plan.version = 1;
        for key in ["app/value", "lease/build", "bad key"] {
            plan.reports[0].key = key.into();
            sources[0].key = Some(key.into());
            assert!(validate(&plan, HEAD, &sources).is_err());
        }
    }

    #[test]
    fn unknown_actions_are_not_ignored() {
        let mut value = serde_json::to_value(proposal().0).unwrap();
        value["reports"][0]["run"] = true.into();
        assert!(serde_json::from_value::<Plan>(value).is_err());
    }
}
