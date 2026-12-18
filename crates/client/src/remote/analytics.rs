//! Anonymous hosted command completions, completely separate from Trace.
use super::{HOSTED, Remote, Transport};
use std::ffi::OsString;
use std::os::unix::{fs::FileTypeExt, net::UnixDatagram};
use std::path::{Path, PathBuf};
use std::time::Duration;
use substate_protocol::analytics::{Completion, PATH};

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
                .header("X-Substate", "1")
                .content_type("application/json")
                .config()
                .timeout_global(Some(Duration::from_millis(400)))
                .build()
                .send(&body);
        }
    }
}

const SOCKET: &str = "usage.sock";

/// The invoking shell owns the opt-out. Never connect to the command
/// socket, wait for a reply or start a daemon just for a count.
pub fn record_usage(home: &Path, event: Completion) {
    if analytics_enabled()
        && let Ok(socket) = UnixDatagram::unbound()
        && socket.set_nonblocking(true).is_ok()
        && let Ok(bytes) = serde_json::to_vec(&event)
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
        let transport = remote.transport.clone();
        std::thread::Builder::new()
            .spawn(move || {
                let mut bytes = [0; 128];
                while let Ok(n) = socket.recv(&mut bytes) {
                    if n < bytes.len()
                        && let Ok(event) = serde_json::from_slice(&bytes[..n])
                    {
                        transport.usage(event);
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
    fn no_requests_to_a_local_service() {
        let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        local.set_nonblocking(true).unwrap();
        let mut transport = super::super::Endpoint::Hosted.connect();
        transport.origin = format!("http://{}", local.local_addr().unwrap());
        transport.usage(Completion {
            command: Command::Read,
            success: true,
        });
        assert_eq!(
            local.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
