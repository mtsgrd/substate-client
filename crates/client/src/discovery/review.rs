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

    /// What would be proposed, the commit it is for and the evidence for it.
    struct Case {
        plan: Plan,
        head: &'static str,
        source: Candidate,
    }

    fn case() -> Case {
        let row = report();
        Case {
            head: HEAD,
            source: Candidate {
                path: row.path.clone(),
                line: row.line,
                key: Some(row.key.clone()),
                kind: "status".into(),
            },
            plan: Plan {
                version: 1,
                revision: HEAD.into(),
                reports: vec![row],
            },
        }
    }

    /// Whether it is still accepted after this change.
    fn accepted(change: impl FnOnce(&mut Case)) -> bool {
        let mut case = case();
        change(&mut case);
        validate(&case.plan, case.head, &[case.source]).is_ok()
    }

    #[test]
    fn exact_current_evidence_only() {
        assert!(accepted(|_| ()));
        assert!(!accepted(|case| case.head = "old"));
        assert!(!accepted(|case| case.source.line += 1));
        assert!(!accepted(|case| case.source.path = "other.sh".into()));
        assert!(!accepted(|case| case.source.key = Some("deploy/api".into())));
        assert!(!accepted(|case| case.source.key = None));
    }

    #[test]
    fn reject_an_invalid_plan_even_when_a_source_matches() {
        assert!(!accepted(|case| case.plan.reports.push(report())));
        assert!(!accepted(|case| case.plan.reports.clear()));
        assert!(!accepted(|case| case.plan.version = 2));
    }

    #[test]
    fn reject_an_invalid_label_or_key_even_when_a_source_matches() {
        for label in ["", "label\nline", "deploy\u{202e}web", &"x".repeat(121)] {
            assert!(!accepted(|case| case.plan.reports[0].label = label.into()));
        }
        for key in ["Lease/build", "bad key"] {
            assert!(!accepted(|case| {
                case.plan.reports[0].key = key.into();
                case.source.key = Some(key.into());
            }));
        }
    }

    #[test]
    fn unknown_actions_are_not_ignored() {
        let mut value = serde_json::to_value(case().plan).unwrap();
        value["reports"][0]["run"] = true.into();
        assert!(serde_json::from_value::<Plan>(value).is_err());
    }
}
