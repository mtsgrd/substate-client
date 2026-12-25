//! Hosted command completions under the account's counting value, or a
//! random install value until the service has given one. Completely
//! separate from Trace.
use super::{HOSTED, Remote, Transport};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::{
    fs::{FileTypeExt, OpenOptionsExt},
    net::UnixDatagram,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use substate_protocol::analytics::{ACCOUNT, Account, Completion, Lookup, PATH};
use substate_protocol::wire;

pub(super) fn analytics_enabled() -> bool {
    enabled(|key| std::env::var_os(key))
}

fn enabled(get: impl Fn(&str) -> Option<OsString>) -> bool {
    get("SUBSTATE_ANALYTICS").is_none_or(|v| v == "1")
        && get("SUBSTATE_MODE").is_none_or(|v| v == "hosted")
        && ["DO_NOT_TRACK", "CI", "TEST_TMPDIR", "SUBSTATE_FIXTURE"]
            .iter()
            .all(|key| get(key).is_none())
}

impl Transport {
    // Login has no daemon yet. Reuse its TLS connection, with a short
    // overall deadline. Never send the pairing bearer or follow redirects.
    pub(super) fn usage(&self, event: Completion) {
        if self.origin == HOSTED
            && let Ok(body) = serde_json::to_vec(&event)
        {
            let _ = self
                .agent
                .post(format!("{HOSTED}{PATH}"))
                .header(wire::GUARD.0, wire::GUARD.1)
                .content_type("application/json")
                .config()
                .timeout_global(Some(Duration::from_millis(400)))
                .build()
                .send(&body);
        }
    }
}

const SOCKET: &str = "usage.sock";
pub(super) const INSTALL: &str = "analytics-id";
/// The value the service gave for the account this home is paired with.
pub(super) const KEPT_ACCOUNT: &str = "analytics-account";

fn kept(path: &Path) -> Option<[u8; 16]> {
    fs::read(path).ok()?.try_into().ok()
}

fn keep(path: &Path, value: [u8; 16]) -> Option<[u8; 16]> {
    // Another invocation may make it first: whichever file exists wins.
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => file.write_all(&value).ok().map(|()| value),
        Err(_) => kept(path),
    }
}

/// What this home counts under: its account's value once fetched, so a
/// person's installs and browsers are one, else the install's own.
pub(super) fn identity(home: &Path) -> Option<[u8; 16]> {
    kept(&home.join(KEPT_ACCOUNT)).or_else(|| install(home))
}

/// A login pairs the home with what may be another account.
pub(super) fn forget_account(home: &Path) {
    let _ = fs::remove_file(home.join(KEPT_ACCOUNT));
}

impl Remote {
    /// Ask once for the paired account's value and keep it. None from a
    /// service that has none to give, as for an operator's machine.
    pub(super) fn adopt_account(&self, home: &Path) -> Option<[u8; 16]> {
        let path = home.join(KEPT_ACCOUNT);
        if path.symlink_metadata().is_ok() {
            return kept(&path);
        }
        if self.transport.origin != HOSTED {
            return None;
        }
        let Account { value } = self.post(ACCOUNT, &Lookup {}).ok()?;
        keep(&path, value)
    }
}

/// The private home's random value, made the first time a count is sent
/// and read back after that. It names no account, machine or repository.
/// Removing the file starts a new one. None when it cannot be kept, so the
/// count goes without one.
fn install(home: &Path) -> Option<[u8; 16]> {
    let path = home.join(INSTALL);
    if let Some(kept) = kept(&path) {
        return Some(kept);
    }
    let mut made = [0; 16];
    getrandom04::fill(&mut made).ok()?;
    keep(&path, made)
}

/// The invoking shell owns the opt-out. Never connect to the command
/// socket, wait for a reply or start a daemon just for a count.
pub fn record_usage(home: &Path, mut event: Completion) {
    if analytics_enabled()
        && event.command.counted()
        && let Ok(socket) = UnixDatagram::unbound()
        && socket.set_nonblocking(true).is_ok()
        && let Ok(bytes) = {
            event.install = identity(home);
            serde_json::to_vec(&event)
        }
    {
        let _ = socket.send_to(&bytes, home.join(SOCKET));
    }
}

/// One lossy kernel queue per hosted daemon. Only the daemon lock holder
/// may bind this socket in the private home or remove it after a crash.
pub struct UsageListener(PathBuf);

impl UsageListener {
    pub fn start(home: &Path, remote: &Remote) -> Option<Self> {
        if remote.transport.origin != HOSTED {
            return None;
        }
        let path = home.join(SOCKET);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        {
            std::fs::remove_file(&path).ok()?;
        }
        let socket = UnixDatagram::bind(&path).ok()?;
        let listener = Self(path);
        let remote = remote.clone();
        let home = home.to_owned();
        std::thread::Builder::new()
            .spawn(move || {
                let mut bytes = [0; 256];
                // Ask for the account's value on the first count, which
                // only a shell that left analytics on sends, and once only.
                let mut account = None;
                while let Ok(n) = socket.recv(&mut bytes) {
                    if n < bytes.len()
                        && let Ok(mut event) = serde_json::from_slice::<Completion>(&bytes[..n])
                    {
                        if let Some(value) =
                            *account.get_or_insert_with(|| remote.adopt_account(&home))
                        {
                            event.install = Some(value);
                        }
                        remote.transport.usage(event);
                    }
                }
            })
            .ok()?;
        Some(listener)
    }
}

impl Drop for UsageListener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::analytics::Command;

    #[test]
    fn only_ordinary_hosted_runs_count() {
        assert!(enabled(|_| None));
        for (key, value) in [
            ("SUBSTATE_ANALYTICS", "0"),
            ("SUBSTATE_ANALYTICS", "false"),
            ("SUBSTATE_MODE", "fixture"),
            ("SUBSTATE_MODE", "hosted_smoke"),
            ("SUBSTATE_FIXTURE", "login"),
            ("DO_NOT_TRACK", "1"),
            ("CI", "true"),
            ("TEST_TMPDIR", "/tmp"),
        ] {
            assert!(!enabled(|name| (key == name).then(|| value.into())));
        }
    }

    #[test]
    fn a_home_keeps_one_private_install_value() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let [first, second] = [(); 2].map(|()| install(home.path()).unwrap());
        let file = fs::metadata(home.path().join(INSTALL)).unwrap();
        assert_eq!(first, second);
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn removing_the_file_resets_the_value() {
        let home = tempfile::tempdir().unwrap();
        let first = install(home.path()).unwrap();
        fs::remove_file(home.path().join(INSTALL)).unwrap();
        assert_ne!(install(home.path()).unwrap(), first);
    }

    #[test]
    fn a_file_that_holds_no_such_value_is_never_sent_or_replaced() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(INSTALL);
        fs::write(&file, b"short").unwrap();
        assert_eq!(install(home.path()), None);
        assert_eq!(fs::read(file).unwrap(), b"short");
    }

    #[test]
    fn a_home_counts_under_the_first_account_kept_beside_its_own_value() {
        let home = tempfile::tempdir().unwrap();
        let own = identity(home.path());
        let kept = [7, 8].map(|n| keep(&home.path().join(KEPT_ACCOUNT), [n; 16]));
        assert_eq!(kept, [Some([7; 16]); 2]);
        assert_eq!(identity(home.path()), Some([7; 16]));
        assert_eq!(install(home.path()), own);
    }

    #[test]
    fn a_home_counts_under_its_own_value_after_another_login() {
        let home = tempfile::tempdir().unwrap();
        let own = install(home.path());
        keep(&home.path().join(KEPT_ACCOUNT), [7; 16]);
        forget_account(home.path());
        assert_eq!(identity(home.path()), own);
    }

    #[test]
    fn no_requests_to_a_local_service() {
        let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        local.set_nonblocking(true).unwrap();
        let mut transport = super::super::Endpoint::Hosted.connect();
        transport.origin = format!("http://{}", local.local_addr().unwrap());
        transport.usage(Completion {
            command: Command::Start,
            success: true,
            install: None,
        });
        assert_eq!(
            local.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
