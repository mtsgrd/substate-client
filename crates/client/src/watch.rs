//! A viewer owns its network requests and output. Neither a slow service nor
//! stdout backpressure can stall the daemon or take another reader's advice.
mod subscription;
use crate::{Home, fixture_mode, registration};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::getppid;
use serde::Serialize;
use std::io::{self, Write};
use substate_client::remote::Remote;
use substate_protocol::SessionId;
use substate_protocol::keys::{Operation, Record, Source};

#[derive(Serialize)]
pub(super) struct Snapshot<'a> {
    key: &'a str,
    version: u64,
    /// Null for a key that was never set or has been cleared.
    value: Option<&'a serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a Source>,
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    expires_at: Option<u64>,
}

pub(super) fn project<'a>(key: &'a str, record: Option<&'a Record>) -> Snapshot<'a> {
    Snapshot {
        key,
        version: record.map_or(0, |r| r.version),
        value: record.and_then(|r| r.value.as_ref()),
        commit: record.and_then(|r| r.commit.as_deref()),
        detail: record.and_then(|r| r.detail.as_deref()),
        link: record.and_then(|r| r.link.as_deref()),
        source: record.map(|r| &r.source),
        expires_at: record.and_then(|r| r.expires_at),
    }
}

impl Snapshot<'_> {
    /// The status alone, for views that leave a writer's free text out.
    pub(super) fn without_detail(mut self) -> Self {
        self.detail = None;
        self
    }
}

fn emit(key: &str, record: Option<&Record>, out: &mut impl Write) -> io::Result<()> {
    emit_json(&project(key, record), out)
}

fn emit_json(value: &impl Serialize, out: &mut impl Write) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    out.flush()
}

pub(super) use substate_protocol::keys::validate_key;

// Resolve the registration once. A reused session name must never redirect
// a viewer to another registration. Remote reads stay outside the daemon.
pub(super) struct Reader {
    home: Home,
    session: SessionId,
    name: String,
    remote: Option<Remote>,
    checkout: (std::path::PathBuf, substate_protocol::RepositoryId),
}

impl Reader {
    pub(super) fn open(name: &str) -> io::Result<Self> {
        if fixture_mode()? {
            return Err(io::Error::other("status watch requires a live worktree"));
        }
        let home = Home::private()?;
        let session = registration::registration(&home, name)?;
        let checkout = crate::git_setup::checkout()?;
        let remote = if home.is_embedded() {
            None
        } else {
            Some(Remote::open(home.path()).map_err(io::Error::other)?)
        };
        Ok(Self {
            home,
            session,
            name: name.into(),
            remote,
            checkout,
        })
    }

    pub(super) fn active(&self) -> io::Result<bool> {
        Ok(crate::listener::status(&self.home, &self.name)?
            .is_some_and(|s| s.registration == self.session))
    }

    pub(super) fn status(&self, key: &str) -> Result<Option<Record>, &'static str> {
        if let Some(remote) = &self.remote {
            return remote.status(&self.session, key);
        }
        validate_key(key)?;
        let stream = self
            .home
            .connect()
            .map_err(|_| "local daemon unavailable")?
            .ok_or("daemon stopped")?;
        let mut bytes = vec![];
        crate::exchange(
            stream,
            crate::Request::LocalStatus {
                id: SessionId(self.name.clone()),
                guard: self.session.clone(),
                checkout: self.checkout.clone(),
                key: key.into(),
            },
            &mut bytes,
        )
        .map_err(|_| "local status unavailable or session changed")?;
        serde_json::from_slice(&bytes).map_err(|_| "invalid local status")
    }
}

pub(super) fn read(key: &str, name: &str) -> io::Result<()> {
    emit_json(&current(key, name)?, &mut io::stdout().lock())
}

/// A key as `read KEY --json` prints it.
pub(super) fn current(key: &str, name: &str) -> io::Result<serde_json::Value> {
    validate_key(key).map_err(io::Error::other)?;
    let record = Reader::open(name)?.status(key).map_err(io::Error::other)?;
    Ok(serde_json::to_value(project(key, record.as_ref()))?)
}

/// Set a key to a JSON value as `set KEY VALUE --session NAME` does, and
/// return it as saved. A workspace answers with what it committed; the
/// local daemon has saved it when the command returns.
pub(super) fn saved(
    key: &str,
    value: &serde_json::Value,
    lasts: Option<&str>,
    name: &str,
) -> io::Result<serde_json::Value> {
    let text = serde_json::to_string(value)?;
    let mut words = vec!["set", key, &text];
    words.extend(lasts.into_iter().flat_map(|time| ["--for", time]));
    let reader = Reader::open(name)?;
    let Some(remote) = &reader.remote else {
        words.extend(["--session", name]);
        crate::session_command(&words, false, io::sink())?;
        return current(key, name);
    };
    let crate::Action::Keys(operation) = crate::Action::parse(&words)? else {
        return Err(io::Error::other(crate::HELP));
    };
    let record = remote
        .snapshot(&reader.session, &operation)
        .map_err(io::Error::other)?;
    Ok(serde_json::to_value(project(key, record.as_ref()))?)
}

/// `set KEY VALUE … --json` writes through the workspace and prints the
/// committed snapshot, so a script learns the version it wrote.
pub(super) fn set(words: &[&str], name: &str) -> io::Result<()> {
    let crate::Action::Keys(operation) = crate::Action::parse(words)? else {
        return Err(io::Error::other(crate::HELP));
    };
    let Operation::Set { key, .. } = &operation else {
        return Err(io::Error::other(crate::HELP));
    };
    let key = key.clone();
    write(&key, operation, name)
}

pub(super) fn write(key: &str, operation: Operation, name: &str) -> io::Result<()> {
    let reader = Reader::open(name)?;
    let remote = reader
        .remote
        .ok_or_else(|| io::Error::other("set --json requires a configured workspace"))?;
    let record = remote
        .snapshot(&reader.session, &operation)
        .map_err(io::Error::other)?;
    emit(key, record.as_ref(), &mut io::stdout().lock())
}

pub(super) fn connected(
    stdout: &io::Stdout,
    caller: Option<rustix::process::Pid>,
    seconds: i64,
) -> io::Result<bool> {
    let mut fds = [PollFd::new(stdout, PollFlags::HUP | PollFlags::ERR)];
    let timeout = Timespec {
        tv_sec: seconds,
        tv_nsec: 0,
    };
    poll(&mut fds, Some(&timeout))?;
    let flags = fds[0].revents();
    // macOS reports POLLNVAL immediately for some valid devices, including /dev/null.
    if flags.contains(PollFlags::NVAL) {
        std::thread::sleep(std::time::Duration::from_secs(seconds.unsigned_abs()));
    }
    if flags.intersects(PollFlags::HUP | PollFlags::ERR) || getppid() != caller {
        return Ok(false);
    }
    Ok(true)
}

fn snapshot(home: &Home, request: &crate::Request) -> io::Result<crate::FileView> {
    let stream = home
        .connect()?
        .ok_or_else(|| io::Error::other("daemon stopped"))?;
    crate::send(&stream, request)?;
    match crate::read_reply(&mut io::BufReader::new(stream))? {
        crate::Reply::FileView(view) => Ok(view),
        crate::Reply::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::other("expected file view")),
    }
}

pub(super) fn file(path: &str, name: &str) -> io::Result<()> {
    substate_protocol::validate_path(path).map_err(io::Error::other)?;
    if path.starts_with('-') || fixture_mode()? {
        return Err(io::Error::other(
            "expected a relative path in a live worktree",
        ));
    }
    let caller = getppid();
    let home = Home::private()?;
    let request = crate::Request::FileView {
        id: SessionId(name.to_owned()),
        guard: registration::registration(&home, name)?,
        checkout: crate::git_setup::checkout()?,
        path: path.into(),
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut last = None;
    loop {
        let view = snapshot(&home, &request)?;
        if last.as_ref() != Some(&view) {
            emit_json(&view, &mut out)?;
            last = Some(view);
        }
        if !connected(&stdout, caller, 1)? {
            return Ok(());
        }
    }
}

/// What `watch --json` prints for one wake: each changed key as it is now,
/// then the wake's own words when it says more than that.
pub(super) fn changed(
    name: &str,
    keys: &[String],
    wake: Option<&String>,
    out: &mut impl Write,
) -> io::Result<()> {
    if !keys.is_empty() {
        let reader = Reader::open(name)?;
        for key in keys {
            let record = reader.status(key).map_err(io::Error::other)?;
            emit(key, record.as_ref(), out)?;
        }
    }
    match wake {
        Some(text) => emit_json(&serde_json::json!({"wake": text.trim_end()}), out),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use substate_protocol::keys::Writer;

    fn record(version: u64) -> Record {
        Record {
            key: "test/login".into(),
            value: Some("ready".into()),
            status: "ready".into(),
            commit: Some("a17c9e2".into()),
            detail: Some("Published".into()),
            link: None,
            version,
            position: 99,
            source: Source {
                kind: Writer::Webhook,
                id: "deploy".into(),
                at: 7,
            },
            expires_at: None,
        }
    }

    #[test]
    fn a_key_prints_its_value_on_one_line_and_null_once_cleared() {
        let value = json!({"text":"first\nsecond","nested":[null,false]});
        for (held, version) in [(None, 0), (Some(Some(value)), 1), (Some(None), 2)] {
            let expected = json!([held.clone().flatten(), version]);
            let held = held.map(|value| Record {
                value,
                ..record(version)
            });
            let mut out = vec![];
            emit("demo", held.as_ref(), &mut out).unwrap();
            let printed: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(json!([printed["value"], printed["version"]]), expected);
            assert_eq!(out.iter().filter(|&&byte| byte == b'\n').count(), 1);
        }
    }

    #[test]
    fn a_key_prints_what_its_writer_said_of_it() {
        let printed = serde_json::to_value(project("demo", Some(&record(1)))).unwrap();
        assert_eq!(printed["detail"], "Published");
    }
}
