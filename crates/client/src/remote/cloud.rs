//! A cloud container's own access. It swaps a setup key for a short-lived
//! token and keeps the token in the home, where every process reads it.
//! Nothing renews on a timer: the request that finds the token half spent
//! replaces it, so a container paused for a day needs no special case.
use super::{
    CHECKPOINT, CLOUD_LOCK, DAEMON_LOCK, Endpoint, HOSTED, Machine, PAIRED, Transport, configured,
    paired, validate_token,
};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use substate_protocol::{
    RepositoryId,
    pairing::{CLOUD, CloudGrant, CloudRun, RENEW, Renew},
};
use ureq::http::Uri;
use ureq::tls::{Certificate, PemItem, RootCerts, parse_pem};
use ureq::{Error, Proxy, ProxyProtocol};

/// The setup key itself, where no proxy outside the container adds it.
pub const KEY_VARIABLE: &str = "SUBSTATE_KEY";
pub(super) const DENIED: &str =
    "cloud key refused. It may be revoked or expired. Create a new one under Cloud agents in Setup";
const SAVE: &str = "cannot save the cloud credential";
/// Where Debian and Ubuntu keep every root, a proxy's own among them.
const SYSTEM_ROOTS: &str = "/etc/ssl/certs/ca-certificates.crt";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Run {
    pub(super) run: String,
    /// Unix seconds from which a request first replaces the token.
    renew_at: u64,
    pub(super) network: Network,
}

/// How this container reaches the service. Only a cloud run has one: a
/// paired computer keeps to a direct connection and the built-in roots.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Network {
    proxy: Option<String>,
    roots: Option<PathBuf>,
}

fn certificates(path: &Path) -> Vec<Certificate<'static>> {
    parse_pem(&fs::read(path).unwrap_or_default())
        .filter_map(|item| match item {
            Ok(PemItem::Certificate(certificate)) => Some(certificate),
            _ => None,
        })
        .collect()
}

impl Network {
    fn detect(get: &impl Fn(&str) -> Option<OsString>) -> Self {
        let text = |name: &str| get(name).and_then(|value| value.into_string().ok());
        let direct = ["no_proxy", "NO_PROXY"]
            .into_iter()
            .find_map(text)
            .is_some_and(|list| list.split(',').any(|entry| bypasses(entry.trim())));
        let proxy = ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
            .into_iter()
            .filter(|_| !direct)
            .filter_map(text)
            .find(|url| usable(url).is_some());
        let roots = ["SSL_CERT_FILE", "CURL_CA_BUNDLE", "REQUESTS_CA_BUNDLE"]
            .into_iter()
            .filter_map(|name| get(name).map(PathBuf::from))
            .chain([SYSTEM_ROOTS.into()])
            .find(|path| path.is_absolute() && !certificates(path).is_empty());
        Self { proxy, roots }
    }

    pub(super) fn proxy(&self) -> Option<Proxy> {
        self.proxy.as_deref().and_then(usable)
    }

    pub(super) fn roots(&self) -> RootCerts {
        match self.roots.as_deref().map(certificates) {
            Some(found) if !found.is_empty() => RootCerts::from(found),
            _ => RootCerts::WebPki,
        }
    }
}

fn usable(url: &str) -> Option<Proxy> {
    Proxy::new(url)
        .ok()
        .filter(|proxy| matches!(proxy.protocol(), ProxyProtocol::Http | ProxyProtocol::Https))
}

/// Whether a `NO_PROXY` entry covers the service.
fn bypasses(entry: &str) -> bool {
    let proxy = Proxy::builder(ProxyProtocol::Http)
        .host("proxy")
        .no_proxy(entry)
        .build();
    proxy.is_ok_and(|proxy| proxy.is_no_proxy(&Uri::from_static(HOSTED)))
}

/// What says this is a container that may join by itself.
pub struct Environment {
    key: Option<String>,
    run: Option<String>,
    network: Network,
}

impl Environment {
    /// None anywhere but a cloud container or where a key was given.
    pub fn detect() -> Option<Self> {
        Self::from(&|name| std::env::var_os(name))
    }

    fn from(get: &impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        let key = key_from(get);
        let claude = get("CLAUDE_CODE_REMOTE").is_some_and(|value| value == "true");
        (claude || key.is_some()).then(|| Self {
            key,
            run: get("CLAUDE_CODE_REMOTE_SESSION_ID")
                .filter(|_| claude)
                .and_then(|value| value.into_string().ok())
                .filter(|value| !value.is_empty()),
            network: Network::detect(get),
        })
    }

    /// Whether the key is in the environment, not added by a proxy.
    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }
}

fn key_from(get: &impl Fn(&str) -> Option<OsString>) -> Option<String> {
    get(KEY_VARIABLE)?
        .into_string()
        .ok()
        .map(|key| key.trim().to_owned())
        .filter(|key| validate_token(key).is_ok())
}

pub(super) fn key() -> Option<String> {
    key_from(&|name| std::env::var_os(name))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Join {
    Joined,
    /// The run already has its access.
    Held,
    /// The same run, whose daemon has to pick up another way out.
    Moved,
    /// This home belongs to a computer or an operator.
    Paired,
    /// The service saw no key it accepts.
    Refused,
}

/// The run this home belongs to, if a cloud container's.
pub fn run(home: &Path) -> Option<String> {
    Some(paired(home).ok()??.cloud?.run)
}

fn lock(home: &Path, name: &str) -> Result<File, &'static str> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .mode(0o600)
        .write(true)
        .open(home.join(name))
        .map_err(|_| "cannot lock the Substate home")
}

fn guard(home: &Path) -> Result<File, &'static str> {
    let file = lock(home, CLOUD_LOCK)?;
    file.lock().map_err(|_| "cannot lock the Substate home")?;
    Ok(file)
}

/// Replace the credential whole. The caller holds the lock.
fn save(home: &Path, machine: &Machine) -> Result<(), &'static str> {
    validate_token(&machine.token)?;
    let tmp = home.join("cloud.tmp");
    let _ = fs::remove_file(&tmp);
    let written = OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            serde_json::to_writer(&mut file, machine)?;
            file.sync_all()?;
            fs::rename(&tmp, home.join(PAIRED))
        });
    if written.is_err() {
        let _ = fs::remove_file(tmp);
    }
    written.map_err(|_| SAVE)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Give this container its access, unless it has it.
pub fn join(
    home: &Path,
    repository: &RepositoryId,
    environment: &Environment,
) -> Result<Join, &'static str> {
    let transport =
        Endpoint::Hosted.connect_through(Some(&environment.network), environment.key.clone());
    join_by(home, repository, environment, &transport)
}

fn join_by(
    home: &Path,
    repository: &RepositoryId,
    environment: &Environment,
    transport: &Transport,
) -> Result<Join, &'static str> {
    let _guard = guard(home)?;
    let held = match paired(home)? {
        Some(Machine { cloud: None, .. }) => return Ok(Join::Paired),
        None if configured(home).map_err(|_| "cannot read service configuration")? => {
            return Ok(Join::Paired);
        }
        held => held,
    };
    if held.as_ref().is_some_and(|m| m.repository != *repository) {
        return Err(
            "this container joined Substate for another repository. A cloud key covers one repository",
        );
    }
    if let Some(mut machine) = held
        && let Some(cloud) = &mut machine.cloud
        && environment.run.as_ref().is_none_or(|run| *run == cloud.run)
    {
        if cloud.network == environment.network {
            return Ok(Join::Held);
        }
        cloud.network = environment.network.clone();
        save(home, &machine)?;
        return Ok(Join::Moved);
    }
    let run = match &environment.run {
        Some(run) => run.clone(),
        None => random()?,
    };
    let grant = match transport.exchange_key(&run)? {
        Ok(grant) => grant,
        Err(Error::StatusCode(401)) => return Ok(Join::Refused),
        Err(error) => return Err(transport.failure(CLOUD, &error)),
    };
    // Joining changes how checkouts find their daemon, as a login does. A
    // home copied from another container also brings that run's sessions.
    let daemon = lock(home, DAEMON_LOCK)?;
    daemon.try_lock().map_err(
        |_| "a daemon is using this home. Run substate daemon stop, then substate start again",
    )?;
    let _ = fs::remove_file(home.join(CHECKPOINT));
    let machine = Machine {
        endpoint: Endpoint::Hosted,
        token: grant.token,
        repository: repository.clone(),
        cloud: Some(Run {
            run,
            renew_at: now().saturating_add(grant.expires_in / 2),
            network: environment.network.clone(),
        }),
    };
    save(home, &machine)?;
    Ok(Join::Joined)
}

fn random() -> Result<String, &'static str> {
    use std::fmt::Write as _;
    let mut bytes = [0; 16];
    getrandom04::fill(&mut bytes).map_err(|_| "cannot name this container's run")?;
    Ok(bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    }))
}

type Granted = Result<Result<CloudGrant, Error>, &'static str>;

impl Transport {
    fn exchange_key(&self, run: &str) -> Granted {
        self.granted(CLOUD, &CloudRun { run: run.into() }, None)
    }

    fn granted(&self, endpoint: &str, request: &impl Serialize, token: Option<&str>) -> Granted {
        match self.attempt(endpoint, request, token, None)? {
            Ok(reply) => super::decode(reply).map(Ok),
            Err(error) => Ok(Err(error)),
        }
    }

    /// The run's token, replaced first when half spent, or when the service
    /// just refused `rejected`.
    pub(super) fn cloud_token(
        &self,
        home: &Path,
        rejected: Option<&str>,
    ) -> Result<String, &'static str> {
        const LOST: &str = "missing cloud credential";
        let current = |machine: &Machine| match rejected {
            Some(token) => machine.token != token,
            None => machine
                .cloud
                .as_ref()
                .is_some_and(|run| now() < run.renew_at),
        };
        let machine = paired(home)?.ok_or(LOST)?;
        if current(&machine) {
            return Ok(machine.token);
        }
        // Renewing with a token already replaced would end the run, so only
        // one process renews and the rest take what it got.
        let _guard = guard(home)?;
        let mut machine = paired(home)?.ok_or(LOST)?;
        if current(&machine) {
            return Ok(machine.token);
        }
        let run = machine.cloud.as_mut().ok_or(LOST)?;
        let (mut endpoint, mut reply) =
            (RENEW, self.granted(RENEW, &Renew {}, Some(&machine.token))?);
        if matches!(reply, Err(Error::StatusCode(401))) {
            (endpoint, reply) = (CLOUD, self.exchange_key(&run.run)?);
        }
        match reply {
            Ok(grant) => {
                run.renew_at = now().saturating_add(grant.expires_in / 2);
                machine.token = grant.token;
                save(home, &machine)?;
                Ok(machine.token)
            }
            // A token that is only half spent outlasts a short outage.
            Err(error) if rejected.is_none() && !matches!(error, Error::StatusCode(401)) => {
                Ok(machine.token)
            }
            Err(error) => Err(self.failure(endpoint, &error)),
        }
    }
}

#[cfg(test)]
mod tests;
