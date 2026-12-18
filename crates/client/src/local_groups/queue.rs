//! One short registry lock serializes arrivals and admissions. Each ticket
//! is exclusively locked by its owner. A crash or cancellation releases that
//! lock in the kernel, even when the owner cannot run any cleanup code.
use crate::{Home, live::unique_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufReader, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use substate_protocol::groups::{Group, Job, State, validate_limit, validate_name};

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
enum Phase {
    Waiting,
    Launching,
    Running,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Ticket {
    id: String,
    name: String,
    order: u64,
    limit: u32,
    phase: Phase,
    owner: u32,
}

impl Ticket {
    pub fn id(&self) -> &str {
        &self.id
    }

    fn filename(&self) -> String {
        format!("{}.job", self.id)
    }
}

pub(super) struct Queue<'a> {
    home: &'a Home,
    jobs: Home,
    _lock: File,
    tickets: Vec<Ticket>,
}

// Never follow a link to a checkout or open a device as configuration.
fn regular(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta)
            if meta.is_file()
                && meta.uid() == rustix::process::geteuid().as_raw()
                && meta.mode() & 0o077 == 0
                && meta.len() <= 1024 * 1024 =>
        {
            Ok(true)
        }
        Ok(_) => Err(io::Error::other("unsafe local group file")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn defaults(home: &Home) -> io::Result<BTreeMap<String, u32>> {
    let path = home.path().join("limits.json");
    if !regular(&path)? {
        return Ok(BTreeMap::new());
    }
    let values: BTreeMap<String, u32> = serde_json::from_reader(BufReader::new(File::open(path)?))
        .map_err(|_| io::Error::other("expected a name-to-limit map in limits.json"))?;
    for (name, &limit) in &values {
        validate_name(name).map_err(io::Error::other)?;
        validate_limit(limit).map_err(io::Error::other)?;
    }
    Ok(values)
}

impl<'a> Queue<'a> {
    pub fn open(home: &'a Home) -> io::Result<Self> {
        let jobs = Home::open(home.path().join("queue"))?;
        regular(&jobs.path().join("queue.lock"))?;
        let lock = jobs.lock_file("queue.lock")?;
        lock.lock()?;
        let mut tickets = Vec::new();
        // Finish enumeration before removing stale tickets.
        let entries = fs::read_dir(jobs.path())?.collect::<io::Result<Vec<_>>>()?;
        for entry in entries {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "job")
                || !path
                    .file_stem()
                    .and_then(|id| id.to_str())
                    .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                continue;
            }
            regular(&path)?;
            let file = File::open(&path)?;
            match file.try_lock_shared() {
                Ok(()) => fs::remove_file(path)?,
                Err(TryLockError::WouldBlock) => {
                    let ticket: Ticket = serde_json::from_reader(BufReader::new(file))?;
                    if path != jobs.path().join(ticket.filename()) {
                        return Err(io::Error::other("invalid local ticket"));
                    }
                    tickets.push(ticket);
                }
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
        tickets.sort_unstable_by_key(|ticket| ticket.order);
        Ok(Self {
            home,
            jobs,
            _lock: lock,
            tickets,
        })
    }

    // Replace both the phase and its lock in one rename. A successor can
    // always see a live owner, including while the wrapper hands off its slot.
    fn publish(&self, ticket: &Ticket) -> io::Result<File> {
        let path = self.jobs.path().join("next");
        match fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        file.lock()?;
        file.write_all(&serde_json::to_vec(ticket)?)?;
        fs::rename(path, self.jobs.path().join(ticket.filename()))?;
        Ok(file)
    }

    pub fn join(&self, name: &str, requested: Option<u32>) -> io::Result<(Ticket, File)> {
        let pin = defaults(self.home)?.get(name).copied();
        let live = self
            .tickets
            .iter()
            .find(|t| t.name == name)
            .map(|t| t.limit);
        let limit = live
            .or(pin)
            .or(requested)
            .ok_or_else(|| io::Error::other("supply --limit on first use of a local group"))?;
        if [pin, requested].into_iter().flatten().any(|n| n != limit) {
            return Err(io::Error::other(format!(
                "conflicting limit for {name} (limit {limit})"
            )));
        }
        let ticket = Ticket {
            id: unique_id().map_err(io::Error::other)?,
            name: name.into(),
            order: self.tickets.last().map_or(1, |t| t.order + 1),
            limit,
            phase: Phase::Waiting,
            owner: std::process::id(),
        };
        let lock = self.publish(&ticket)?;
        Ok((ticket, lock))
    }

    pub fn claim(&self, id: &str) -> io::Result<File> {
        let parent = rustix::process::getppid().map(rustix::process::Pid::as_raw_nonzero);
        let ticket = self
            .tickets
            .iter()
            .find(|t| {
                t.id == id
                    && t.phase == Phase::Launching
                    && parent.is_some_and(|p| p.get() as u32 == t.owner)
            })
            .ok_or_else(|| io::Error::other("missing local job admission"))?;
        let claimed = Ticket {
            id: ticket.id.clone(),
            name: ticket.name.clone(),
            phase: Phase::Running,
            owner: std::process::id(),
            ..*ticket
        };
        self.publish(&claimed)
    }

    pub fn groups(&self) -> io::Result<Vec<Group>> {
        let mut groups = BTreeMap::new();
        for (name, limit) in defaults(self.home)? {
            groups.insert(
                name.clone(),
                Group {
                    name,
                    limit,
                    detail: None,
                    jobs: vec![],
                },
            );
        }
        for t in &self.tickets {
            let group = groups.entry(t.name.clone()).or_insert_with(|| Group {
                name: t.name.clone(),
                limit: t.limit,
                detail: None,
                jobs: vec![],
            });
            group.limit = t.limit;
            let state = match t.phase {
                Phase::Waiting => State::Waiting,
                Phase::Launching | Phase::Running => State::Running,
            };
            group.jobs.push(Job {
                id: t.id.clone(),
                state,
            });
        }
        Ok(groups.into_values().collect())
    }

    // A follower waits on its immediate predecessor's admission or death.
    // Only the queue head waits for capacity, across all occupied slots.
    pub fn admit(&self, ticket: &mut Ticket) -> io::Result<Admission> {
        let earlier = self
            .tickets
            .iter()
            .filter(|t| t.name == ticket.name && t.order < ticket.order);
        let open = |t: &Ticket| File::open(self.jobs.path().join(t.filename()));
        if let Some(previous) = earlier.clone().rfind(|t| t.phase == Phase::Waiting) {
            return Ok(Admission::Wait(vec![open(previous)?]));
        }
        if earlier.clone().count() >= ticket.limit as usize {
            return Ok(Admission::Wait(
                earlier.map(open).collect::<io::Result<_>>()?,
            ));
        }
        ticket.phase = Phase::Launching;
        self.publish(ticket).map(Admission::Launch)
    }
}

pub(super) enum Admission {
    Launch(File),
    Wait(Vec<File>),
}
