//! An untrusted display proposal. Only the dashboard can activate a copy.
use crate::{checks::validate_commit, keys::validate_key, validate_path, validate_task_title};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const PROPOSAL_KEY: &str = "dashboard/proposal";
pub const MAX_REPORTS: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: u32,
    pub revision: String,
    pub reports: Vec<Report>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub path: String,
    pub line: usize,
    pub key: String,
    pub label: String,
}

impl Plan {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != 1 {
            return Err("unsupported proposal version");
        }
        validate_commit(&self.revision)?;
        if !(1..=MAX_REPORTS).contains(&self.reports.len()) {
            return Err("invalid number of pinned reports");
        }
        let mut keys = BTreeSet::new();
        for report in &self.reports {
            validate_path(&report.path)?;
            if report.path.len() > 256
                || !report
                    .path
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
                || !(1..=524_288).contains(&report.line)
            {
                return Err("invalid report location");
            }
            validate_key(&report.key)?;
            validate_task_title(&report.label)?;
            if !keys.insert(&report.key) {
                return Err("duplicate report key");
            }
        }
        Ok(())
    }
}
