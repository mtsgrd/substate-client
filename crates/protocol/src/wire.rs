//! Versioned service exchange, independent of the daemon's local IPC.
//! A transport binds one authorised registration to each exchange.
//! The caller cannot select a person, audience or machine in a request.
use crate::{Batch, Registration, Service, WorkingSet};
use serde::{Deserialize, Serialize};

/// Operator-only endpoint. Paired machines use `pairing::STREAM`.
pub const STREAM: &str = "/v1/stream/events";

/// One machine subscribes to its own registrations on a single SSE stream.
/// Replace the subscription when membership changes. Events are hints only.
/// A client reads from its committed delivery cursor on READY and CHANGED.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscribe {
    pub sessions: Vec<crate::SessionId>,
}

pub const READY: &str = "ready";
pub const CHANGED: &str = "changed";
pub const REVOKED: &str = "revoked";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "version",
    content = "body",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum Frame<T> {
    V1(T),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Checks { commit: String },
    Keys { operation: crate::keys::Operation },
    Repository { operation: crate::github::Operation },
    Report { work: WorkingSet },
    Wait { after: u64 },
}

// Responses tolerate new fields within the same version.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Response {
    Checks { snapshot: crate::checks::Snapshot },
    Keys { records: Vec<crate::keys::Record> },
    Repository { records: Vec<crate::github::Record> },
    Report { position: u64 },
    Wait { batch: Option<Batch> },
}

impl Frame<Request> {
    /// Pass service failures to the transport. Never put internal error strings
    /// into a successful response or silently translate them to an empty wait.
    pub fn dispatch(
        self,
        service: &mut impl Service,
        authenticated: &Registration,
    ) -> Result<Frame<Response>, &'static str> {
        let Self::V1(request) = self;
        let reply = match request {
            Request::Checks { commit } => {
                crate::checks::validate_commit(&commit)?;
                if !matches!(authenticated.scope.audience, crate::Audience::Personal(_)) {
                    return Err("checks require a personal audience");
                }
                Response::Checks {
                    snapshot: service.checks(authenticated, &commit)?,
                }
            }
            Request::Keys { operation } => {
                operation.validate()?;
                Response::Keys {
                    records: service.keys(authenticated, operation)?,
                }
            }
            Request::Repository { operation } => Response::Repository {
                records: service.repository(authenticated, operation)?,
            },
            Request::Report { work } => {
                if !matches!(authenticated.scope.audience, crate::Audience::Personal(_))
                    && (work.repository_name.is_some()
                        || work.task_title.is_some()
                        || work.session_name.is_some())
                {
                    return Err("display labels require a personal audience");
                }
                work.validate()?;
                Response::Report {
                    position: service.report(authenticated, work)?,
                }
            }
            Request::Wait { after } => Response::Wait {
                batch: service.wait(authenticated, after)?,
            },
        };
        Ok(Frame::V1(reply))
    }
}
