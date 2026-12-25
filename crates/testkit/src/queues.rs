//! What a runner asks of the queue `deploy`, with its jobs numbered.
use substate_protocol::groups::Request;

pub const DEPLOY: &str = "deploy";

#[must_use]
pub fn job(n: usize) -> String {
    format!("{n:032x}")
}

/// Which job of a queue this is.
///
/// # Panics
/// On a job that `job` didn't name.
#[must_use]
pub fn number(job: &str) -> usize {
    usize::from_str_radix(job, 16).expect("a job of the test's")
}

#[must_use]
pub fn run(name: &str, limit: u32, n: usize) -> Request {
    Request::Run {
        name: name.into(),
        limit,
        job: job(n),
        session: None,
    }
}

#[must_use]
pub fn finish(n: usize) -> Request {
    Request::Finish {
        name: DEPLOY.into(),
        job: job(n),
    }
}

#[must_use]
pub fn clear(n: usize) -> Request {
    Request::Clear {
        name: DEPLOY.into(),
        job: job(n),
    }
}
