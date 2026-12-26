//! A personal, revision-scoped read. Missing reports never count as a pass.
//! Positions belong to this stream, versions to one publisher's record.
use serde::{Deserialize, Serialize};

pub const LIMIT: usize = 64;
pub const TOO_MANY: &str = "too many checks for one revision";

/// A full object ID that names a commit: Git's all-zero ID names none.
pub fn validate_commit(commit: &str) -> Result<(), &'static str> {
    if crate::is_object_id(commit) && !crate::is_null_object_id(commit) {
        Ok(())
    } else {
        Err("expected a full lowercase commit ID")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Unknown,
    Pending,
    Passed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub publisher: String,
    pub key: String,
    pub status: Status,
    pub version: Option<u64>,
    pub attempt: Option<u64>,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub commit: String,
    pub position: u64,
    pub status: Status,
    pub checks: Vec<Check>,
}

impl Snapshot {
    /// This summarizes observed results only. It never grants readiness.
    pub fn new(commit: &str, position: u64, checks: Vec<Check>) -> Result<Self, &'static str> {
        validate_commit(commit)?;
        if checks.len() > LIMIT {
            return Err(TOO_MANY);
        }
        let status = [
            Status::Failed,
            Status::Pending,
            Status::Unknown,
            Status::Passed,
        ]
        .into_iter()
        .find(|s| checks.iter().any(|c| c.status == *s))
        .unwrap_or(Status::Unknown);
        Ok(Self {
            commit: commit.into(),
            position,
            status,
            checks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Check, LIMIT, Snapshot, Status, validate_commit};

    fn check(status: Status) -> Check {
        Check {
            name: "test".into(),
            publisher: "ci".into(),
            key: "land/topic".into(),
            status,
            version: Some(1),
            attempt: None,
            link: None,
        }
    }

    #[test]
    fn bounded_exact_selection() {
        let commit = "a".repeat(40);
        for id in [
            "main",
            "abc1234",
            &"0".repeat(40),
            &"F".repeat(40),
            &"z".repeat(64),
        ] {
            assert!(validate_commit(id).is_err());
        }
        assert!(validate_commit(&"f".repeat(64)).is_ok());
        assert!(Snapshot::new(&commit, 1, vec![check(Status::Passed); LIMIT]).is_ok());
        assert!(Snapshot::new(&commit, 1, vec![check(Status::Passed); LIMIT + 1]).is_err());
    }

    #[test]
    fn only_a_full_id_of_zeros_is_null() {
        let one = format!("{}1", "0".repeat(39));
        let ids = [0, 1, 39, 40, 63, 64].map(|zeros| "0".repeat(zeros));
        let null = ids.iter().chain([&one]);
        let null = null.filter(|id| crate::is_null_object_id(id));
        assert_eq!(null.map(String::len).collect::<Vec<_>>(), [40, 64]);
    }

    fn summary(statuses: &[Status]) -> Status {
        let checks = statuses.iter().copied().map(check).collect();
        Snapshot::new(&"a".repeat(40), 7, checks).unwrap().status
    }

    #[test]
    fn a_summary_is_the_gravest_report_in_either_order() {
        let graver = [
            Status::Passed,
            Status::Unknown,
            Status::Pending,
            Status::Failed,
        ];
        for (one, other) in (0..4).flat_map(|one| (0..4).map(move |other| (one, other))) {
            let pair = [graver[one], graver[other]];
            assert_eq!(summary(&pair), graver[one.max(other)], "{pair:?}");
        }
    }

    #[test]
    fn no_reports_are_not_a_pass() {
        assert_eq!(summary(&[]), Status::Unknown);
    }
}
