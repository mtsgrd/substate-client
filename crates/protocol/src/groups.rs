//! Concurrency limits apply to jobs. No process arguments or caller-selected
//! workspace identity cross the wire.
use crate::keys::{validate_detail, validate_key};
use serde::{Deserialize, Serialize};

pub const OPERATOR: &str = "/v1/workspace/groups";
pub const PAIRED: &str = "/pair/groups";
pub const GRANTED: &str = "granted";
pub const WAITING: &str = "waiting";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List,
    Create {
        name: String,
        limit: u32,
        detail: Option<String>,
    },
    Run {
        name: String,
        job: String,
    },
    Finish {
        name: String,
        job: String,
    },
    Resolve {
        name: String,
        job: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub limit: u32,
    pub detail: Option<String>,
    pub jobs: Vec<Job>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Waiting,
    Running,
    Uncertain,
}

pub fn validate_limit(limit: u32) -> Result<(), &'static str> {
    if limit == 0 {
        return Err("group limit must be positive");
    }
    Ok(())
}

pub fn validate_name(name: &str) -> Result<(), &'static str> {
    validate_key(name).map_err(|_| "invalid group name")
}

impl Request {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::List => Ok(()),
            Self::Create {
                name,
                limit,
                detail,
            } => {
                validate_name(name)?;
                validate_limit(*limit)?;
                validate_detail(detail.as_deref())
            }
            Self::Run { name, job } | Self::Finish { name, job } | Self::Resolve { name, job } => {
                validate_name(name)?;
                if job.len() != 32
                    || !job
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                {
                    return Err("invalid job ID");
                }
                Ok(())
            }
        }
    }
}

#[test]
fn jobs_carry_only_the_group_and_opaque_id() {
    let run = |job| Request::Run {
        name: "deploy/staging".into(),
        job,
    };
    assert!(run("ab".repeat(16)).validate().is_ok());
    assert!(run("AB".repeat(16)).validate().is_err());
    assert!(run("0".repeat(31)).validate().is_err());
    assert!(validate_limit(0).is_err());
    assert!(validate_name("bad name").is_err());
}
