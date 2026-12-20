//! A viewer owns its network requests and output. Neither a slow service nor
//! stdout backpressure can stall the daemon or take another reader's advice.
use crate::{Home, fixture_mode, public};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::getppid;
use serde::Serialize;
use std::io::{self, Read, Write};
use substate_client::remote::Remote;
use substate_protocol::keys::{
    MAX_APP_BYTES, Operation, Record, Source, readable_key, validate_app_key,
};
use substate_protocol::{SessionId, checks};

#[derive(Serialize)]
pub(super) struct Snapshot<'a> {
    key: &'a str,
    version: u64,
    value: Option<Value<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'a Source>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Value<'a> {
    App(&'a serde_json::Value),
    Status {
        status: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        link: Option<&'a str>,
    },
}

pub(super) fn project<'a>(key: &'a str, record: Option<&'a Record>) -> io::Result<Snapshot<'a>> {
    let value = match record {
        None => None,
        Some(r) if key.starts_with("app/") => match (r.status.as_str(), &r.value) {
            ("deleted", None) => None,
            ("present", Some(v)) if !v.is_null() => Some(Value::App(v)),
            _ => return Err(io::Error::other("invalid application value")),
        },
        Some(r) => Some(Value::Status {
            status: &r.status,
            commit: r.commit.as_deref(),
            link: r.link.as_deref(),
        }),
    };
    Ok(Snapshot {
        key,
        version: record.map_or(0, |r| r.version),
        value,
        source: record.map(|r| &r.source),
    })
}

fn emit(key: &str, record: Option<&Record>, out: &mut impl Write) -> io::Result<()> {
    emit_json(&project(key, record)?, out)
}

fn emit_json(value: &impl Serialize, out: &mut impl Write) -> io::Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    writeln!(out)?;
    out.flush()
}

fn poll_snapshots<T>(
    mut read: impl FnMut() -> Result<T, &'static str>,
    mut pause: impl FnMut(i64) -> io::Result<bool>,
    mut accept: impl FnMut(T) -> io::Result<()>,
) -> io::Result<()> {
    let mut delay = 1;
    loop {
        match read() {
            Err("service unavailable") => delay = (delay * 2).min(16),
            Err(error) => return Err(io::Error::other(error)),
            Ok(value) => {
                delay = 1;
                accept(value)?;
            }
        }
        if !pause(delay)? {
            return Ok(());
        }
    }
}

fn follow(
    key: &str,
    read: impl FnMut() -> Result<Option<Record>, &'static str>,
    pause: impl FnMut(i64) -> io::Result<bool>,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut seen = None;
    poll_snapshots(read, pause, |record| {
        let version = record.as_ref().map_or(0, |r| r.version);
        if seen.is_none_or(|last| version > last) {
            emit(key, record.as_ref(), out)?;
            seen = Some(version);
        }
        Ok(())
    })
}

fn follow_checks(
    read: impl FnMut() -> Result<checks::Snapshot, &'static str>,
    pause: impl FnMut(i64) -> io::Result<bool>,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut last: Option<checks::Snapshot> = None;
    poll_snapshots(read, pause, |next| {
        // The stream also advances on unrelated writes. Remember its high
        // water mark even when the requested checks have not changed.
        if last.as_ref().is_some_and(|s| next.position < s.position) {
            return Ok(());
        }
        if last
            .as_ref()
            .is_none_or(|s| s.status != next.status || s.checks != next.checks)
        {
            emit_json(&next, out)?;
        }
        last = Some(next);
        Ok(())
    })
}

pub(super) use substate_protocol::keys::named_key;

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
        let session = public::registration(&home, name)?;
        let checkout =
            crate::git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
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
        Ok(crate::codex::status(&self.home, &self.name)?
            .is_some_and(|s| s.registration == self.session))
    }

    pub(super) fn status(&self, key: &str) -> Result<Option<Record>, &'static str> {
        if let Some(remote) = &self.remote {
            return remote.status(&self.session, key);
        }
        named_key(key)?;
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
    readable_key(key).map_err(io::Error::other)?;
    let record = Reader::open(name)?.status(key).map_err(io::Error::other)?;
    emit(key, record.as_ref(), &mut io::stdout().lock())
}

fn mutation(verb: &str, key: &str, flags: &[&str], input: impl Read) -> io::Result<Operation> {
    validate_app_key(key).map_err(io::Error::other)?;
    let if_version = match flags {
        [] => None,
        ["--if-version", raw] => Some(
            raw.parse()
                .map_err(|_| io::Error::other("invalid version"))?,
        ),
        _ => return Err(io::Error::other("expected [--if-version N]")),
    };
    let key = key.into();
    if verb == "delete" {
        return Ok(Operation::Delete { key, if_version });
    }
    let mut body = Vec::new();
    input
        .take(MAX_APP_BYTES as u64 + 1)
        .read_to_end(&mut body)?;
    if body.len() > MAX_APP_BYTES {
        return Err(io::Error::other("JSON input too large"));
    }
    let value =
        serde_json::from_slice(&body).map_err(|_| io::Error::other("expected one JSON value"))?;
    let op = Operation::Put {
        key,
        value,
        if_version,
    };
    op.validate().map_err(io::Error::other)?;
    Ok(op)
}

pub(super) fn change(verb: &str, key: &str, flags: &[&str], name: &str) -> io::Result<()> {
    let operation = mutation(verb, key, flags, io::stdin().lock())?;
    write_application(key, operation, name)
}

pub(super) fn write_application(key: &str, operation: Operation, name: &str) -> io::Result<()> {
    let reader = Reader::open(name)?;
    let remote = reader
        .remote
        .ok_or_else(|| io::Error::other("application writes require a configured workspace"))?;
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
        guard: public::registration(&home, name)?,
        checkout: crate::git_setup::discover(&std::env::current_dir()?)
            .map_err(io::Error::other)?,
        path: path.into(),
    };
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut last = None;
    loop {
        let view = snapshot(&home, &request)?;
        if last.as_ref() != Some(&view) {
            serde_json::to_writer(&mut out, &view)?;
            writeln!(out)?;
            out.flush()?;
            last = Some(view);
        }
        if !connected(&stdout, caller, 1)? {
            return Ok(());
        }
    }
}

fn pause_for<'a>(
    reader: &'a Reader,
    stdout: &'a io::Stdout,
) -> impl Fn(i64) -> io::Result<bool> + 'a {
    let caller = getppid();
    move |seconds| {
        if !connected(stdout, caller, seconds)? {
            return Ok(false);
        }
        // Never follow a local name onto a new registration after end.
        reader.active()
    }
}

pub(super) fn run(key: &str, name: &str) -> io::Result<()> {
    readable_key(key).map_err(io::Error::other)?;
    let reader = Reader::open(name)?;
    let stdout = io::stdout();
    follow(
        key,
        || reader.status(key),
        pause_for(&reader, &stdout),
        &mut stdout.lock(),
    )
}

pub(super) fn checks(commit: &str, name: &str, watch: bool) -> io::Result<()> {
    checks::validate_commit(commit).map_err(io::Error::other)?;
    let reader = Reader::open(name)?;
    let remote = reader
        .remote
        .as_ref()
        .ok_or_else(|| io::Error::other("checks require a configured workspace"))?;
    let read = || remote.check_snapshot(&reader.session, commit);
    let stdout = io::stdout();
    if watch {
        follow_checks(read, pause_for(&reader, &stdout), &mut stdout.lock())
    } else {
        emit_json(&read().map_err(io::Error::other)?, &mut stdout.lock())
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
            value: None,
            status: "ready".into(),
            commit: Some("a17c9e2".into()),
            detail: Some("not part of the view".into()),
            link: None,
            paths: vec!["local/path".into()],
            holders: vec![],
            queue: vec![],
            resource_created: false,
            slots: 0,
            term: 0,
            version,
            position: 99,
            source: Source {
                kind: Writer::Webhook,
                id: "deploy".into(),
                at: 7,
            },
        }
    }

    #[test]
    fn checks_ignore_unrelated_positions_but_report_retries_and_removals() {
        let commit = "a".repeat(40);
        let empty = |pos| checks::Snapshot::new(&commit, pos, vec![]).unwrap();
        let passed = |pos, attempt| {
            let check = checks::Check {
                name: "test".into(),
                publisher: "ci".into(),
                key: "land/topic".into(),
                status: checks::Status::Passed,
                version: None,
                attempt: Some(attempt),
                link: None,
            };
            checks::Snapshot::new(&commit, pos, vec![check]).unwrap()
        };
        let mut reads = [
            Ok(empty(1)),
            Err("service unavailable"),
            Ok(empty(3)),
            Ok(passed(2, 1)),
            Ok(passed(4, 1)),
            Ok(passed(5, 1)),
            Ok(passed(6, 2)),
            Ok(empty(7)),
            Err("machine access denied"),
        ]
        .into_iter();
        let mut out = vec![];
        let error = follow_checks(|| reads.next().unwrap(), |_| Ok(true), &mut out).unwrap_err();
        assert_eq!(error.to_string(), "machine access denied");
        let snapshots: Vec<checks::Snapshot> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(snapshots, [empty(1), passed(4, 1), passed(6, 2), empty(7)]);
        out.clear();
        assert!(follow_checks(|| Err("denied"), |_| unreachable!(), &mut out).is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn require_one_bounded_application_value() {
        let put = |body: &[u8]| mutation("write", "app/demo", &["--if-version", "0"], body);
        let value = json!({"a":[1, true, null]});
        assert_eq!(
            put(value.to_string().as_bytes()).unwrap(),
            Operation::Put {
                key: "app/demo".into(),
                value,
                if_version: Some(0)
            }
        );
        for body in ["null", "", "true false", "{secret}"] {
            assert!(put(body.as_bytes()).is_err());
        }
        assert!(put(&vec![b' '; MAX_APP_BYTES + 1]).is_err());
        assert!(mutation("delete", "lease/key", &[], io::empty()).is_err());
        assert!(mutation("delete", "app/demo", &["--if-version", "-1"], io::empty()).is_err());
    }

    #[test]
    fn preserve_app_values_and_distinguish_tombstones_from_absence() {
        let key = "app/demo";
        let mut r = record(1);
        r.status = "present".into();
        r.key = key.into();
        r.value = Some(json!({"text":"first\nsecond","nested":[null,false]}));
        let mut out = vec![];
        emit(key, None, &mut out).unwrap();
        emit(key, Some(&r), &mut out).unwrap();
        r.value = None;
        assert!(emit(key, Some(&r), &mut out).is_err());
        r.version = 2;
        r.status = "deleted".into();
        emit(key, Some(&r), &mut out).unwrap();
        let rows: Vec<serde_json::Value> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], json!({"key":key,"value":null,"version":0}));
        assert_eq!(rows[1]["value"]["text"], "first\nsecond");
        assert_eq!(rows[2]["version"], 2);
        assert!(rows[2]["value"].is_null());
    }

    #[test]
    fn absence_then_latest_without_repeating_or_regressing_after_retry() {
        let mut reads = [
            Ok(None),
            Ok(Some(record(1))),
            Err("service unavailable"),
            Err("service unavailable"),
            Ok(Some(record(1))),
            Ok(Some(record(4))),
            Ok(Some(record(2))),
            Err("machine access denied"),
        ]
        .into_iter();
        let mut delays = vec![];
        let mut out = vec![];
        let error = follow(
            "test/login",
            || reads.next().unwrap(),
            |delay| {
                delays.push(delay);
                Ok(true)
            },
            &mut out,
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "machine access denied");
        assert_eq!(delays, [1, 1, 2, 4, 1, 1, 1]);
        let snapshots: Vec<serde_json::Value> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let expected = |version| {
            json!({
                "key":"test/login", "version": version,
                "value":{"status":"ready","commit":"a17c9e2"},
                "source":{"kind":"webhook","id":"deploy","at":7}
            })
        };
        assert_eq!(
            snapshots,
            [
                json!({"key":"test/login", "version":0, "value":null}),
                expected(1),
                expected(4)
            ]
        );
    }

    #[test]
    fn changes_during_first_read_converge_without_another_notification() {
        let mut version = 1;
        let mut out = vec![];
        let mut pauses = 0;
        follow(
            "test/login",
            || {
                let snapshot = record(version);
                // Two commits after the read, before the viewer receives the reply.
                version = 3;
                Ok(Some(snapshot))
            },
            |_| {
                pauses += 1;
                Ok(pauses < 2)
            },
            &mut out,
        )
        .unwrap();
        let lines = String::from_utf8(out).unwrap();
        let versions: Vec<_> = lines
            .lines()
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line).unwrap()["version"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert_eq!(versions, [1, 3]);
    }
}
