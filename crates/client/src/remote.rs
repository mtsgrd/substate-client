//! The machine token and its destination stay together. The operator's
//! existing loopback configuration and paired machines use the same transport.
mod analytics;
pub use analytics::{UsageListener, record_usage};
mod events;
mod groups;
mod login;
mod snapshots;
pub use events::EventStream;
pub use login::pair;
pub use snapshots::Update;

use serde::{Deserialize, Serialize};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{fs, os::unix::fs::MetadataExt, path::Path, time::Duration};
use substate_protocol::{
    Batch, Registration, RepositoryId, Service, SessionId, WorkingSet, checks,
    github::{Operation, Record},
    groups::{OPERATOR, PAIRED as GROUPS_PAIRED},
    keys, pairing, public,
    wire::{self, Frame, Request, Response},
};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

pub const PAIRING_DENIED: &str =
    "machine access denied. To pair again, run substate login with a fresh private SUBSTATE_HOME";
pub const UNKNOWN_RESOURCE: &str = "unknown resource";
const HOSTED: &str = "https://substate.dev";
const PAIRED: &str = "paired.json";
const OPERATOR_TOKEN: &str = "token";

// Only private directories with this exact shape can coexist with a new pairing.
pub const LOCAL: &str = "l-";
pub const PREFIX_LEN: usize = 12;

pub fn valid_prefix(s: &str) -> bool {
    s.len() == PREFIX_LEN && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn configured(home: &Path) -> std::io::Result<bool> {
    for file in [
        PAIRED,
        OPERATOR_TOKEN,
        "paired.tmp",
        "port",
        "cert.pem",
        "live.json",
    ] {
        match home.join(file).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(_) => return Ok(true),
        }
    }
    Ok(false)
}

/// Skip a doomed cold start. The daemon still checks permissions and reads
/// the credential itself, so no secret is passed to the child process.
pub fn require_machine(home: &Path) -> std::io::Result<()> {
    if !home.join(PAIRED).try_exists()? && !home.join(OPERATOR_TOKEN).try_exists()? {
        return Err(std::io::Error::other(
            "run substate login in this Git worktree or select a configured SUBSTATE_HOME",
        ));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Machine {
    endpoint: Endpoint,
    token: String,
    repository: RepositoryId,
}

// Never take a URL from a checkout, challenge or environment variable.
#[derive(Serialize, Deserialize)]
enum Endpoint {
    Hosted,
    Local { port: u16, certificate: Vec<u8> },
}

impl Endpoint {
    fn local(port: u16, pem: &[u8]) -> Result<Self, &'static str> {
        if port == 0 {
            return Err("invalid port");
        }
        let cert = Certificate::from_pem(pem).map_err(|_| "invalid service certificate")?;
        Ok(Self::Local {
            port,
            certificate: cert.der().to_vec(),
        })
    }

    fn connect(&self) -> Transport {
        let (origin, roots) = match self {
            Self::Hosted => (HOSTED.to_owned(), RootCerts::WebPki),
            Self::Local { port, certificate } => (
                format!("https://127.0.0.1:{port}"),
                RootCerts::from([Certificate::from_der(certificate).to_owned()]),
            ),
        };
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(3)))
            .tls_config(TlsConfig::builder().root_certs(roots).build())
            .build()
            .into();
        Transport {
            agent,
            origin,
            denied: Arc::default(),
        }
    }
}

#[derive(Clone)]
struct Transport {
    agent: ureq::Agent,
    origin: String,
    denied: Arc<AtomicBool>,
}

impl Transport {
    fn failure(&self, endpoint: &str, e: &ureq::Error) -> &'static str {
        match e {
            ureq::Error::StatusCode(401) if endpoint == pairing::POLL => "login expired or invalid",
            // A 403 can be scoped to one operation. Only a rejected paired
            // credential stops observation across linked worktrees.
            ureq::Error::StatusCode(401)
                if matches!(
                    endpoint,
                    pairing::EXCHANGE | pairing::STREAM | pairing::SNAPSHOTS
                ) =>
            {
                self.denied.store(true, Ordering::Relaxed);
                PAIRING_DENIED
            }
            ureq::Error::StatusCode(404 | 405 | 501)
                if matches!(endpoint, pairing::SNAPSHOTS | wire::SNAPSHOTS) =>
            {
                "stream_unsupported"
            }
            ureq::Error::StatusCode(429) => "too many requests. Try again later",
            ureq::Error::StatusCode(403) if matches!(endpoint, OPERATOR | GROUPS_PAIRED) => {
                "workspace access denied. Check machine access and membership. Only the organisation owner can create shared groups or resolve their jobs"
            }
            ureq::Error::StatusCode(401 | 403) => "machine access denied",
            ureq::Error::StatusCode(400) => "request rejected",
            ureq::Error::StatusCode(413) => "request exceeds service limits",
            ureq::Error::StatusCode(404) if matches!(endpoint, OPERATOR | GROUPS_PAIRED) => {
                "unknown workspace group or job. Use substate groups --workspace to check names and substate create-group to create a group"
            }
            ureq::Error::StatusCode(409) if matches!(endpoint, OPERATOR | GROUPS_PAIRED) => {
                "workspace group conflict. Check substate groups --workspace"
            }
            ureq::Error::StatusCode(422)
                if endpoint == pairing::EXCHANGE
                    || (endpoint.starts_with("/v1/")
                        && !matches!(endpoint, wire::STREAM | OPERATOR)) =>
            {
                UNKNOWN_RESOURCE
            }
            ureq::Error::StatusCode(409) if matches!(endpoint, wire::STREAM | pairing::STREAM) => {
                events::STALE
            }
            ureq::Error::StatusCode(409) if endpoint == public::ENDPOINT => {
                "public state changed. Preview this worktree again"
            }
            ureq::Error::StatusCode(409) => {
                "key conflict. Check the current version or lease with substate state --session NAME"
            }
            _ => "service unavailable",
        }
    }

    fn send(
        &self,
        endpoint: &str,
        request: &impl serde::Serialize,
        token: Option<&str>,
        stream: bool,
    ) -> Result<ureq::http::Response<ureq::Body>, &'static str> {
        if self.denied.load(Ordering::Relaxed) {
            return Err(PAIRING_DENIED);
        }
        let body = serde_json::to_vec(request).map_err(|_| "invalid request")?;
        let mut request = self
            .agent
            .post(format!("{}{endpoint}", self.origin))
            .content_type("application/json");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if matches!(
            endpoint,
            public::ENDPOINT
                | pairing::START
                | substate_protocol::analytics::ACCOUNT
                | pairing::POLL
                | pairing::EXCHANGE
                | pairing::STREAM
                | pairing::SNAPSHOTS
                | GROUPS_PAIRED
        ) {
            request = request.header("X-Substate", "1");
        }
        if stream {
            // Keep the handshake bounded but allow an indefinite response.
            // A silent socket misses several server keepalives before retry.
            let setup = Some(Duration::from_secs(3));
            request = request
                .header(
                    "Accept",
                    if matches!(endpoint, pairing::SNAPSHOTS | wire::SNAPSHOTS) {
                        wire::NDJSON
                    } else {
                        "text/event-stream"
                    },
                )
                .config()
                .timeout_global(None)
                .timeout_resolve(setup)
                .timeout_connect(setup)
                .timeout_send_request(setup)
                .timeout_send_body(setup)
                .timeout_recv_response(setup)
                .timeout_per_read(Some(Duration::from_secs(32)))
                .build();
        }
        request.send(&body).map_err(|e| self.failure(endpoint, &e))
    }

    fn post<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        request: &impl serde::Serialize,
        token: Option<&str>,
    ) -> Result<Option<T>, &'static str> {
        let mut reply = self.send(endpoint, request, token, false)?;
        if endpoint == pairing::POLL && reply.status() == 202 {
            return Ok(None);
        }
        if reply.status() != 200 {
            return Err("unexpected service response");
        }
        let bytes = reply
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_vec()
            .map_err(|_| "invalid service response")?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "invalid service response")
    }
}

#[derive(Clone)]
pub struct Remote {
    transport: Transport,
    token: String,
    repository: Option<RepositoryId>,
}

fn validate_token(token: &str) -> Result<(), &'static str> {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("invalid machine token");
    }
    Ok(())
}

fn private_file(home: &Path, name: &str) -> Result<String, &'static str> {
    let path = home.join(name);
    let meta = fs::symlink_metadata(&path).map_err(|_| "missing service configuration")?;
    if !meta.is_file()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err("expected private service configuration files");
    }
    fs::read_to_string(path).map_err(|_| "cannot read service configuration")
}

fn paired(home: &Path) -> Result<Option<Machine>, &'static str> {
    match home.join(PAIRED).symlink_metadata() {
        Ok(_) => serde_json::from_str(&private_file(home, PAIRED)?)
            .map(Some)
            .map_err(|_| "invalid paired machine"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("cannot read service configuration"),
    }
}

pub fn paired_repository(home: &Path) -> std::io::Result<Option<RepositoryId>> {
    Ok(paired(home)
        .map_err(std::io::Error::other)?
        .map(|machine| machine.repository))
}

impl Remote {
    pub fn new() -> Result<Self, &'static str> {
        let home = std::env::var_os("SUBSTATE_HOME").ok_or("missing SUBSTATE_HOME")?;
        Self::open(Path::new(&home))
    }

    pub fn open(home: &Path) -> Result<Self, &'static str> {
        let (endpoint, token, repository) = match paired(home)? {
            Some(machine) => (machine.endpoint, machine.token, Some(machine.repository)),
            None => {
                let port = private_file(home, "port")?
                    .trim()
                    .parse()
                    .map_err(|_| "invalid port")?;
                (
                    Endpoint::local(port, private_file(home, "cert.pem")?.as_bytes())?,
                    private_file(home, OPERATOR_TOKEN)?.trim().to_owned(),
                    None,
                )
            }
        };
        validate_token(&token)?;
        Ok(Self {
            transport: endpoint.connect(),
            token,
            repository,
        })
    }

    pub fn pairing_denied(&self) -> bool {
        self.transport.denied.load(Ordering::Relaxed)
    }

    pub fn repository_id(&self) -> Option<&RepositoryId> {
        self.repository.as_ref()
    }

    fn post<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        request: &impl serde::Serialize,
    ) -> Result<T, &'static str> {
        self.transport
            .post(endpoint, request, Some(&self.token))?
            .ok_or("unexpected service response")
    }

    fn exchange(&self, id: &SessionId, request: Request) -> Result<Response, &'static str> {
        let session = &id.0;
        if session.is_empty()
            || session.len() > 128
            || matches!(session.as_str(), "." | "..")
            || !session
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err("invalid session id");
        }
        let frame = Frame::V1(request);
        let Frame::V1(response) = if self.repository.is_some() {
            self.post(
                pairing::EXCHANGE,
                &pairing::Exchange {
                    session: id.clone(),
                    frame,
                },
            )?
        } else {
            self.post(&format!("/v1/{session}"), &frame)?
        };
        Ok(response)
    }

    pub fn routing(
        &self,
        id: &SessionId,
        operation: substate_protocol::routing::Operation,
    ) -> Result<substate_protocol::routing::Preferences, &'static str> {
        operation.validate()?;
        match self.exchange(id, Request::Routing { operation })? {
            Response::Routing { preferences } => Ok(preferences),
            _ => Err("invalid routing response"),
        }
    }

    /// A check result can only describe the exact commit requested.
    pub fn check_snapshot(
        &self,
        id: &SessionId,
        commit: &str,
    ) -> Result<checks::Snapshot, &'static str> {
        checks::validate_commit(commit)?;
        let request = Request::Checks {
            commit: commit.into(),
        };
        let Response::Checks { snapshot } = self.exchange(id, request)? else {
            return Err("invalid checks response");
        };
        Self::validate_checks(commit, snapshot)
    }

    fn validate_checks(
        commit: &str,
        snapshot: checks::Snapshot,
    ) -> Result<checks::Snapshot, &'static str> {
        let expected = checks::Snapshot::new(commit, snapshot.position, snapshot.checks)?;
        if snapshot.commit != commit || expected.status != snapshot.status {
            return Err("invalid checks response");
        }
        Ok(expected)
    }

    /// Independent, read-only status lookup for a locally registered session.
    pub fn status(&self, id: &SessionId, key: &str) -> Result<Option<keys::Record>, &'static str> {
        let operation = if key.starts_with("app/") {
            keys::Operation::Get { key: key.into() }
        } else {
            keys::Operation::State {
                key: Some(key.into()),
            }
        };
        self.snapshot(id, &operation)
    }

    /// The caller needs the actual committed version, even if another writer
    /// immediately supersedes it. Never follow a write with a separate read.
    pub fn snapshot(
        &self,
        id: &SessionId,
        operation: &keys::Operation,
    ) -> Result<Option<keys::Record>, &'static str> {
        use keys::Operation::{Delete, Get, Put, State};
        let (key, reading) = match operation {
            State { key: Some(key) } | Get { key } => (key, true),
            Put { key, .. } | Delete { key, .. } => (key, false),
            _ => return Err("expected an exact key"),
        };
        operation.validate()?;
        Self::validate_status(key, reading, self.key_request(id, operation.clone())?)
    }

    fn validate_status(
        key: &str,
        reading: bool,
        mut records: Vec<keys::Record>,
    ) -> Result<Option<keys::Record>, &'static str> {
        match records.as_slice() {
            [] if reading => Ok(None),
            [record] if record.key == key && record.version > 0 => Ok(records.pop()),
            _ => Err("invalid status response"),
        }
    }

    fn key_request(
        &self,
        id: &SessionId,
        operation: keys::Operation,
    ) -> Result<Vec<keys::Record>, &'static str> {
        match self.exchange(id, Request::Keys { operation })? {
            Response::Keys { records } => Ok(records),
            _ => Err("expected key response"),
        }
    }

    pub fn public(&self, request: &public::Request) -> Result<public::View, &'static str> {
        self.post(public::ENDPOINT, request)
    }
}

impl Service for Remote {
    fn checks(
        &mut self,
        actor: &Registration,
        commit: &str,
    ) -> Result<checks::Snapshot, &'static str> {
        self.check_snapshot(&actor.session, commit)
    }

    fn keys(
        &mut self,
        actor: &Registration,
        operation: keys::Operation,
    ) -> Result<Vec<keys::Record>, &'static str> {
        self.key_request(&actor.session, operation)
    }

    fn repository(
        &mut self,
        actor: &Registration,
        operation: Operation,
    ) -> Result<Vec<Record>, &'static str> {
        match self.exchange(&actor.session, Request::Repository { operation })? {
            Response::Repository { records } => Ok(records),
            _ => Err("expected repository response"),
        }
    }

    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str> {
        work.validate()?;
        match self.exchange(&actor.session, Request::Report { work })? {
            Response::Report { position } => Ok(position),
            _ => Err("expected report response"),
        }
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        match self.exchange(&actor.session, Request::Wait { after })? {
            Response::Wait { batch } => Ok(batch),
            _ => Err("expected wait response"),
        }
    }
}

#[test]
fn group_permission_errors_explain_roles_without_revoking_the_machine() {
    use ureq::Error::StatusCode;
    let connection = Endpoint::Hosted.connect();
    for endpoint in [OPERATOR, GROUPS_PAIRED] {
        let denied = connection.failure(endpoint, &StatusCode(403));
        assert!(denied.contains("membership") && denied.contains("organisation owner"));
        assert!(!connection.denied.load(Ordering::Relaxed));
    }
    assert_eq!(
        connection.failure(pairing::EXCHANGE, &StatusCode(403)),
        "machine access denied"
    );
}

#[test]
fn missing_resources_have_a_distinct_error_on_both_machine_exchanges() {
    use ureq::Error::StatusCode;
    let connection = Endpoint::Hosted.connect();
    for endpoint in [pairing::EXCHANGE, "/v1/operator"] {
        assert_eq!(
            connection.failure(endpoint, &StatusCode(422)),
            UNKNOWN_RESOURCE
        );
        assert_ne!(
            connection.failure(endpoint, &StatusCode(409)),
            UNKNOWN_RESOURCE
        );
    }
    for endpoint in [
        wire::STREAM,
        pairing::STREAM,
        public::ENDPOINT,
        pairing::POLL,
    ] {
        assert_ne!(
            connection.failure(endpoint, &StatusCode(422)),
            UNKNOWN_RESOURCE
        );
    }
}

#[test]
fn only_an_unauthorised_machine_exchange_disables_further_requests() {
    use ureq::Error::StatusCode;
    let connection = Endpoint::Hosted.connect();
    for (endpoint, status) in [
        (pairing::POLL, 401),
        ("/v1/operator", 401),
        (pairing::EXCHANGE, 403),
        (pairing::EXCHANGE, 503),
        (public::ENDPOINT, 401),
    ] {
        assert_ne!(
            connection.failure(endpoint, &StatusCode(status)),
            PAIRING_DENIED
        );
        assert!(!connection.denied.load(Ordering::Relaxed));
    }
    assert_eq!(
        connection.failure(pairing::EXCHANGE, &StatusCode(401)),
        PAIRING_DENIED
    );
    assert!(connection.denied.load(Ordering::Relaxed));
}
