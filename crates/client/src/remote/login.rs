//! A challenge is never a credential. Only the approved grant is persisted,
//! together with its TLS destination and the local Git common-directory ID.
use super::{DAEMON_LOCK, Endpoint, Machine, PAIRED, PAIRING, STARTUP_LOCK, validate_token};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use substate_protocol::{
    RepositoryId,
    pairing::{Challenge, Grant, POLL, Poll, RepositoryStart, START},
};

const HOME: &str = "login requires a fresh private SUBSTATE_HOME without existing credentials";
const INVALID: &str = "invalid login challenge";
const EXPIRED: &str = "login expired. Run substate login again";

fn fresh(home: &Path) -> Result<(), &'static str> {
    for entry in fs::read_dir(home).map_err(|_| HOME)? {
        let entry = entry.map_err(|_| HOME)?;
        let name = entry.file_name();
        // The base daemon lock excludes active local observers during pairing.
        if name
            .to_str()
            .and_then(|s| s.strip_prefix(super::LOCAL))
            .is_some_and(super::valid_prefix)
            && entry.file_type().map_err(|_| HOME)?.is_dir()
        {
            continue;
        }
        // The counting values outlive a failed or repeated login: neither is a credential.
        if name != DAEMON_LOCK
            && name != STARTUP_LOCK
            && name != super::CLOUD_LOCK
            && name != super::analytics::INSTALL
            && name != super::analytics::KEPT_ACCOUNT
            && name != super::TRACKING
            && name != super::TITLES
            && name != super::OFFERED
        {
            return Err(HOME);
        }
    }
    Ok(())
}

fn install(home: &Path, machine: &Machine) -> Result<(), &'static str> {
    validate_token(&machine.token)?;
    fresh(home)?;
    // Publish a complete file without replacing an existing grant, even if
    // a second writer appears between the freshness check and publication.
    let tmp = home.join(PAIRING);
    let mut file = OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|_| HOME)?;
    let result = (|| {
        serde_json::to_writer(&mut file, machine).map_err(|_| "cannot save machine credentials")?;
        file.sync_all()
            .map_err(|_| "cannot save machine credentials")?;
        fs::hard_link(&tmp, home.join(PAIRED)).map_err(|_| HOME)
    })();
    let _ = fs::remove_file(tmp);
    result
}

fn valid_code(code: &str) -> bool {
    code.len() == 9
        && code.bytes().enumerate().all(|(i, b)| {
            if i == 4 {
                b == b'-'
            } else {
                b.is_ascii_uppercase() || b.is_ascii_digit()
            }
        })
}

fn approve(
    challenge: Challenge,
    origin: &str,
    out: &mut impl Write,
    mut wait: impl FnMut(Duration) -> Duration,
    mut poll: impl FnMut(&Poll) -> Result<Option<Grant>, &'static str>,
) -> Result<Grant, &'static str> {
    if !valid_code(&challenge.user_code)
        || challenge.device_code.is_empty()
        || challenge.interval == 0
        || challenge.interval >= challenge.expires_in
        || challenge.expires_in > 3600
    {
        return Err(INVALID);
    }
    writeln!(
        out,
        "Open {origin}/app and sign in. Choose Personal > Setup > Enter code and enter {} to approve this machine.",
        challenge.user_code
    )
    .and_then(|()| out.flush())
    .map_err(|_| "cannot display login code")?;
    let request = Poll {
        device_code: challenge.device_code,
    };
    let interval = Duration::from_secs(challenge.interval);
    let expires = Duration::from_secs(challenge.expires_in);
    while wait(interval) < expires {
        if let Some(grant) = poll(&request)? {
            return Ok(grant);
        }
    }
    Err(EXPIRED)
}

/// Caller holds the daemon lock so a concurrent start cannot see partial setup.
pub fn pair(
    home: &Path,
    repository: RepositoryId,
    root: &Path,
    local: Option<(u16, &Path)>,
    out: &mut impl Write,
) -> Result<(), &'static str> {
    fresh(home)?;
    let endpoint = match local {
        None => Endpoint::Hosted,
        Some((port, path)) => Endpoint::local(
            port,
            &fs::read(path).map_err(|_| "cannot read service certificate")?,
        )?,
    };
    let transport = endpoint.connect();
    let request = RepositoryStart {
        choose_repository: true,
        repository_name: substate_observation::repository_name(root),
    };
    super::analytics::forget_account(home);
    let result = finish(home, repository, endpoint, &transport, &request, out);
    if result.is_ok()
        && let Ok(remote) = super::Remote::open(home)
    {
        // The daemon says it again when it starts.
        let _ = remote.introduce();
    }
    if super::analytics::analytics_enabled() {
        if result.is_ok()
            && let Ok(remote) = super::Remote::open(home)
        {
            remote.adopt_account(home);
        }
        transport.usage(substate_protocol::analytics::Completion {
            command: substate_protocol::analytics::Command::Login,
            success: result.is_ok(),
            install: super::analytics::identity(home),
        });
    }
    result
}

fn finish(
    home: &Path,
    repository: RepositoryId,
    endpoint: Endpoint,
    transport: &super::Transport,
    request: &RepositoryStart,
    out: &mut impl Write,
) -> Result<(), &'static str> {
    let challenge = transport.post(START, request, None)?.ok_or(INVALID)?;
    let started = Instant::now();
    let grant = approve(
        challenge,
        &transport.origin,
        out,
        |delay| {
            std::thread::sleep(delay);
            started.elapsed()
        },
        |poll| transport.post(POLL, poll, None),
    )?;
    install(
        home,
        &Machine {
            endpoint,
            token: grant.token,
            repository,
            cloud: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::Remote;
    use std::io::BufWriter;
    use std::os::unix::fs::PermissionsExt;

    fn challenge() -> Challenge {
        Challenge {
            device_code: "device-proof".into(),
            user_code: "XY24-ABCD".into(),
            expires_in: 6,
            interval: 2,
        }
    }

    #[test]
    fn only_the_display_code_is_flushed_while_the_proof_is_polled() {
        let mut output = BufWriter::new(Vec::new());
        let mut elapsed = Duration::ZERO;
        let mut pending = true;
        let grant = approve(
            challenge(),
            "https://127.0.0.1:8080",
            &mut output,
            |delay| {
                elapsed += delay;
                elapsed
            },
            |request| {
                assert!(request.device_code == "device-proof");
                Ok(if std::mem::take(&mut pending) {
                    None
                } else {
                    Some(Grant {
                        token: "machine-grant".into(),
                    })
                })
            },
        )
        .unwrap();
        assert!(grant.token == "machine-grant");
        assert_eq!(elapsed, Duration::from_secs(4));
        assert!(output.get_ref() == b"Open https://127.0.0.1:8080/app and sign in. Choose Personal > Setup > Enter code and enter XY24-ABCD to approve this machine.\n");
    }

    #[test]
    fn no_poll_at_or_after_expiry_or_for_an_unsafe_challenge() {
        let mut count = 0;
        let mut elapsed = Duration::ZERO;
        let mut output = Vec::new();
        let result = approve(
            challenge(),
            "https://substate.dev",
            &mut output,
            |delay| {
                elapsed += delay;
                elapsed
            },
            |_| {
                count += 1;
                Ok(None)
            },
        );
        assert_eq!(result.err(), Some(EXPIRED));
        assert_eq!(count, 2);
        output.clear();
        for malformed in [
            Challenge {
                user_code: "ABCD-\nEFG".into(),
                ..challenge()
            },
            Challenge {
                interval: 0,
                ..challenge()
            },
            Challenge {
                expires_in: u64::MAX,
                ..challenge()
            },
        ] {
            let result = approve(
                malformed,
                "",
                &mut output,
                |_| unreachable!(),
                |_| unreachable!(),
            );
            assert_eq!(result.err(), Some(INVALID));
        }
        assert!(output.is_empty());
    }

    #[test]
    fn a_private_grant_reopens_with_its_binding_and_cannot_be_overwritten() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let mut machine = Machine {
            token: "machine-grant".into(),
            endpoint: Endpoint::Hosted,
            repository: RepositoryId("local-original".into()),
            cloud: None,
        };
        install(home, &machine).unwrap();
        let path = home.join(PAIRED);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(home).unwrap().count(), 1);
        machine.token = "replacement".into();
        assert!(install(home, &machine).is_err());
        let remote = Remote::open(home).unwrap();
        assert!(remote.token().unwrap() == "machine-grant");
        assert_eq!(remote.repository_id(), Some(&machine.repository));
        assert_eq!(remote.transport.origin, "https://substate.dev");
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Remote::open(home).is_err());
    }
}
