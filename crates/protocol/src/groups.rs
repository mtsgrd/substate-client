//! A queue limits how many jobs run at once in one store. No process
//! arguments or caller-selected store cross the wire: the store is the
//! authenticated machine's, for the repository it was paired in.
use crate::{SessionId, keys::validate_key};
use serde::{Deserialize, Serialize};

pub const OPERATOR: &str = "/v1/workspace/groups";
pub const PAIRED: &str = "/pair/groups";
pub const GRANTED: &str = "granted";
pub const WAITING: &str = "waiting";
/// Each queue's built-in key lives under `substate/queues/`.
pub const FAMILY: &str = "queues";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Join the queue, creating it on first use. The limit replaces the
    /// queue's current one.
    Run {
        name: String,
        limit: u32,
        job: String,
        /// The session it runs for, where the runner knows of one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
    },
    Finish {
        name: String,
        job: String,
    },
    /// Free an uncertain job's slot once someone has seen it stop.
    Clear {
        name: String,
        job: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub limit: u32,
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
        return Err("queue limit must be positive");
    }
    Ok(())
}

pub fn validate_name(name: &str) -> Result<(), &'static str> {
    validate_key(name).map_err(|_| "invalid queue name")
}

pub fn validate_job(job: &str) -> Result<(), &'static str> {
    if job.len() != 32 || !crate::is_lower_hex(job) {
        return Err("invalid job ID");
    }
    Ok(())
}

impl Request {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Run {
                name,
                limit,
                job,
                session,
            } => {
                validate_limit(*limit)?;
                if session
                    .as_ref()
                    .is_some_and(|id| id.0.is_empty() || id.0.len() > 128)
                {
                    return Err("invalid session ID");
                }
                validate_name(name)?;
                validate_job(job)
            }
            Self::Finish { name, job } | Self::Clear { name, job } => {
                validate_name(name)?;
                validate_job(job)
            }
        }
    }
}

impl Group {
    /// The queue's built-in key: its limit and its jobs by state, each list
    /// in arrival order.
    #[must_use]
    pub fn key(&self) -> serde_json::Value {
        let ids = |state| {
            self.jobs
                .iter()
                .filter(|job| job.state == state)
                .map(|job| job.id.clone())
                .collect::<Vec<_>>()
        };
        serde_json::json!({
            "limit": self.limit,
            "running": ids(State::Running),
            "waiting": ids(State::Waiting),
            "uncertain": ids(State::Uncertain),
        })
    }
}

#[test]
fn jobs_carry_only_the_group_limit_and_opaque_id() {
    let run = |job, limit| Request::Run {
        name: "deploy/staging".into(),
        limit,
        job,
        session: None,
    };
    assert!(run("ab".repeat(16), 1).validate().is_ok());
    assert!(run("ab".repeat(16), 0).validate().is_err());
    assert!(run("AB".repeat(16), 1).validate().is_err());
    assert!(run("0".repeat(31), 1).validate().is_err());
    assert!(validate_name("bad name").is_err());
}

#[test]
fn a_queue_key_lists_jobs_by_state() {
    let job = |id: &str, state| Job {
        id: id.into(),
        state,
    };
    let group = Group {
        name: "sim".into(),
        limit: 1,
        jobs: vec![
            job("a", State::Uncertain),
            job("b", State::Running),
            job("c", State::Waiting),
        ],
    };
    assert_eq!(
        group.key(),
        serde_json::json!({"limit":1,"running":["b"],"waiting":["c"],"uncertain":["a"]})
    );
}
