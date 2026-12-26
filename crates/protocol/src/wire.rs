//! Versioned service exchange, independent of the daemon's local IPC.
//! A transport binds one authorised registration to each exchange.
//! The caller cannot select a person, audience or machine in a request.
use crate::{Batch, Registration, Service, WorkingSet, routing};
use serde::{Deserialize, Serialize};

/// Operator-only endpoint. Paired machines use `pairing::STREAM`.
pub const STREAM: &str = "/v1/stream/events";

/// What Substate's own clients send with every write and a cross-site form cannot, as a
/// header's name and value.
pub const GUARD: (&str, &str) = ("x-substate", "1");

pub const SNAPSHOTS: &str = "/v1/stream/snapshots";
pub const NDJSON: &str = "application/x-ndjson";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viewer {
    pub session: crate::SessionId,
    pub selector: Selector,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Selector {
    Status(String),
    Statuses(Vec<String>),
    Checks(String),
}

impl Selector {
    pub const MAX_STATUSES: usize = 8;

    /// A graph subscription carries only named keys. It neither uploads
    /// the graph nor authorises listing the rest of the private stream.
    pub fn requests(&self) -> Result<Vec<Request>, &'static str> {
        match self {
            Self::Status(key) => {
                crate::keys::validate_key(key)?;
                let operation = crate::keys::Operation::State {
                    key: Some(key.clone()),
                };
                Ok(vec![Request::Keys { operation }])
            }
            Self::Statuses(keys) => {
                if !(1..=Self::MAX_STATUSES).contains(&keys.len()) {
                    return Err("expected a bounded list of statuses");
                }
                let mut unique = std::collections::BTreeSet::new();
                keys.iter()
                    .map(|key| {
                        crate::keys::validate_key(key)?;
                        if !unique.insert(key) {
                            return Err("duplicate status key");
                        }
                        Ok(Request::Keys {
                            operation: crate::keys::Operation::State {
                                key: Some(key.clone()),
                            },
                        })
                    })
                    .collect()
            }
            Self::Checks(commit) => {
                crate::checks::validate_commit(commit)?;
                Ok(vec![Request::Checks {
                    commit: commit.clone(),
                }])
            }
        }
    }
}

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
/// Starts the event that says which release of the client is out. A client
/// that doesn't know it passes over it, as over any other event.
pub const RELEASE: &str = "release ";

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
    Routing {
        operation: routing::Operation,
    },
    Checks {
        commit: String,
    },
    Keys {
        operation: crate::keys::Operation,
    },
    Comments {
        operation: crate::comments::Operation,
    },
    Failures {
        operation: crate::failures::Operation,
    },
    Repository {
        operation: crate::github::Operation,
    },
    Report {
        work: Box<WorkingSet>,
    },
    Wait {
        after: u64,
    },
}

// Responses tolerate new fields within the same version.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Response {
    Routing {
        preferences: routing::Preferences,
    },
    Checks {
        snapshot: crate::checks::Snapshot,
    },
    Keys {
        records: Vec<crate::keys::Record>,
    },
    Comments {
        comments: Vec<crate::comments::Comment>,
    },
    Failures {
        answer: crate::failures::Answer,
    },
    Repository {
        records: Vec<crate::github::Record>,
    },
    Report {
        position: u64,
    },
    Wait {
        batch: Option<Batch>,
    },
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
            Request::Routing { operation } => {
                operation.validate()?;
                if !matches!(authenticated.scope.audience, crate::Audience::Personal(_)) {
                    return Err("routing requires a personal audience");
                }
                Response::Routing {
                    preferences: service.routing(authenticated, operation)?,
                }
            }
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
            Request::Comments { operation } => {
                operation.validate()?;
                if !matches!(authenticated.scope.audience, crate::Audience::Personal(_)) {
                    return Err("comments require a personal audience");
                }
                Response::Comments {
                    comments: service.comments(authenticated, operation)?,
                }
            }
            Request::Failures { operation } => {
                operation.validate()?;
                if !matches!(authenticated.scope.audience, crate::Audience::Personal(_)) {
                    return Err("test failures require a personal audience");
                }
                Response::Failures {
                    answer: service.failures(authenticated, operation)?,
                }
            }
            Request::Repository { operation } => Response::Repository {
                records: service.repository(authenticated, operation)?,
            },
            Request::Report { work } => {
                if !matches!(authenticated.scope.audience, crate::Audience::Personal(_))
                    && (work.repository_name.is_some()
                        || work.task_title.is_some()
                        || work.session_name.is_some()
                        || work.doing.is_some()
                        || work.tool.is_some()
                        || work.tool_session.is_some())
                {
                    return Err("display labels require a personal audience");
                }
                work.validate()?;
                Response::Report {
                    position: service.report(authenticated, *work)?,
                }
            }
            Request::Wait { after } => Response::Wait {
                batch: service.wait(authenticated, after)?,
            },
        };
        Ok(Frame::V1(reply))
    }
}

#[cfg(test)]
fn statuses(count: usize) -> Vec<String> {
    (0..count).map(|n| format!("ci/status-{n}")).collect()
}

#[test]
fn a_graph_viewer_asks_for_each_status_by_its_exact_name() {
    use crate::keys::Operation;
    let names = statuses(Selector::MAX_STATUSES);
    let queries = Selector::Statuses(names.clone()).requests().unwrap();
    let asked = queries.into_iter().map(|query| match query {
        Request::Keys {
            operation: Operation::State { key },
        } => key.unwrap(),
        _ => panic!("expected a read of one key"),
    });
    assert_eq!(asked.collect::<Vec<_>>(), names);
}

#[test]
fn graph_viewers_are_bounded_to_distinct_named_statuses() {
    for invalid in [
        vec![],
        statuses(Selector::MAX_STATUSES + 1),
        vec!["ci/a".into(), "ci/a".into()],
        vec!["ci//secret".into()],
    ] {
        let requests = Selector::Statuses(invalid.clone()).requests();
        assert!(requests.is_err(), "{invalid:?}");
    }
}
