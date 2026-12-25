use crate::live::Binding;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;
use substate_client::{IDLE_TIMEOUT, fixture::Scenario};
use substate_protocol::{RepositoryId, Scope, SessionId, keys::Record};

const GRACE: Duration = Duration::from_secs(5 * 60);

#[derive(Default, Deserialize, Serialize)]
pub struct Session {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<Binding>,
    pub cursor: u64,
    pub unconfirmed: bool,
    pub seen: Option<Duration>,
    // Each deploy key's commit as last printed, so work already said to be
    // live is not said again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub live: BTreeMap<String, String>,
    // The keys whose changes were printed since the service last heard which,
    // for the next watch to end theirs.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub heard: BTreeSet<String>,
    // The version last read of each key by name, oldest first, for a watch of
    // it to wake only for something newer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<(String, u64)>,
    // The comments printed since the service last heard which.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<substate_protocol::comments::Heard>,
    // The news of failing tests told since the service last heard which.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<u64>,
    // A socket is evidence only for the process that owns it.
    #[serde(skip)]
    pub waiting: bool,
    #[serde(skip)]
    pub printing: bool,
    #[serde(skip)]
    pub expected: Option<u64>,
}

/// How many keys a session's reads are remembered for.
const READ: usize = 100;

impl Session {
    pub fn has_read(&mut self, record: &Record) {
        self.read.retain(|(key, _)| *key != record.key);
        self.read.push((record.key.clone(), record.version));
        let extra = self.read.len().saturating_sub(READ);
        self.read.drain(..extra);
    }

    pub fn away_at(&self) -> Option<Duration> {
        if self.waiting {
            None
        } else {
            self.seen.map(|seen| seen.saturating_add(GRACE))
        }
    }

    pub fn active(&self, now: Duration) -> bool {
        self.waiting || self.away_at().is_some_and(|away| away > now)
    }
}

#[derive(Deserialize, Serialize)]
pub struct State {
    pub scope: Option<Scope>,
    // Reloaded from the machine credential, independent of start and live.json.
    #[serde(skip)]
    paired: Option<RepositoryId>,
    /// The cloud container's run, which its registrations are named after.
    #[serde(skip)]
    pub run: Option<String>,
    pub step: usize,
    pub sessions: BTreeMap<SessionId, Session>,
    #[serde(skip)]
    idle_floor: Duration,
}

impl State {
    pub fn fresh(scenario: Option<&Scenario>, now: Duration) -> Self {
        Self {
            scope: scenario.map(|s| s.scope.clone()),
            paired: None,
            run: None,
            step: 0,
            sessions: BTreeMap::new(),
            idle_floor: now,
        }
    }

    pub fn load(path: &Path, scenario: Option<&Scenario>, now: Duration) -> io::Result<Self> {
        let mut state: Self = match File::open(path) {
            Ok(file) => serde_json::from_reader(file)?,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Self::fresh(scenario, now)),
            Err(e) => return Err(e),
        };
        let valid = match scenario {
            Some(s) => {
                state.scope.as_ref() == Some(&s.scope)
                    && state.sessions.iter().all(|(id, session)| {
                        session.binding.is_none()
                            && s.sessions.contains(id)
                            && session.cursor <= state.step as u64
                    })
            }
            None => {
                state.step == 0
                    && state.sessions.values().all(|s| {
                        s.binding
                            .as_ref()
                            .is_some_and(|b| Some(&b.actor.scope) == state.scope.as_ref())
                    })
            }
        };
        if !valid {
            return Err(io::Error::other("incompatible daemon checkpoint"));
        }
        state.idle_floor = now;
        crate::live::Live::identify(&mut state).map_err(io::Error::other)?;
        for session in state.sessions.values_mut() {
            // A clock adjustment across launches is not evidence of activity.
            if !session.active(now) || session.seen.is_some_and(|seen| seen > now) {
                session.seen = None;
            }
        }
        Ok(state)
    }

    pub fn bind_repository(&mut self, paired: Option<&RepositoryId>) -> Result<(), &'static str> {
        if let Some(repository) = paired {
            // Reject a foreign checkpoint before any recovered work can run.
            self.check_repository(repository)?;
            self.paired = Some(repository.clone());
        }
        Ok(())
    }

    pub fn check_repository(&self, repository: &RepositoryId) -> Result<(), &'static str> {
        let expected = self
            .paired
            .as_ref()
            .or_else(|| self.scope.as_ref().map(|s| &s.repository));
        if expected.is_some_and(|id| id != repository) {
            return Err("this repository is not linked to the configured service");
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("tmp");
        // Only the daemon lock owner writes. Discard its incomplete write
        // after a crash, never the last committed checkpoint.
        match fs::remove_file(&tmp) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        // One write: serializing straight to the file makes a system call
        // per token, which cost the serving thread 50-100 ms a save.
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        fs::rename(tmp, path)
    }

    pub fn register(&mut self, id: &SessionId) -> &mut Session {
        self.sessions.entry(id.clone()).or_insert_with(|| Session {
            cursor: self.step as u64,
            ..Session::default()
        })
    }

    pub fn end(&mut self, id: &SessionId, now: Duration) {
        if self.sessions.remove(id).is_some_and(|s| s.active(now)) {
            self.idle_floor = now;
        }
    }

    // Only session-specific evidence extends the lifetime. Status requests
    // and background activity leave the shutdown deadline unchanged.
    pub fn until_exit(&self, now: Duration) -> Option<Duration> {
        let mut idle = self.idle_floor;
        for session in self.sessions.values() {
            if session.waiting {
                return None;
            }
            if let Some(away) = session.away_at() {
                idle = idle.max(away);
            }
        }
        Some((idle + IDLE_TIMEOUT).saturating_sub(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One session, seen at zero, of the scenario's first two.
    fn seen() -> (State, [SessionId; 2]) {
        let scenario = Scenario::login();
        let mut state = State::fresh(Some(&scenario), Duration::ZERO);
        let ids = [0, 1].map(|n: usize| scenario.sessions[n].clone());
        state.register(&ids[0]).seen = Some(Duration::ZERO);
        (state, ids)
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn the_countdown_begins_at_once_with_nothing_registered() {
        let state = State::fresh(Some(&Scenario::login()), Duration::ZERO);
        assert_eq!(state.until_exit(Duration::ZERO), Some(IDLE_TIMEOUT));
    }

    #[test]
    fn a_session_seen_is_active_until_its_grace_is_over() {
        let (state, [id, _]) = seen();
        let active = [GRACE - SECOND, GRACE].map(|now| state.sessions[&id].active(now));
        assert_eq!(active, [true, false]);
    }

    #[test]
    fn the_countdown_begins_as_the_grace_is_over() {
        let (state, _) = seen();
        let left = [Duration::ZERO, IDLE_TIMEOUT - SECOND, IDLE_TIMEOUT]
            .map(|idle| state.until_exit(GRACE + idle));
        assert_eq!(left, [IDLE_TIMEOUT, SECOND, Duration::ZERO].map(Some));
    }

    #[test]
    fn one_waiting_session_holds_the_countdown_and_keeps_no_other_active() {
        let (mut state, [first, second]) = seen();
        state.register(&second).waiting = true;
        let now = IDLE_TIMEOUT * 3;
        let active = [first, second].map(|id| state.sessions[&id].active(now));
        assert_eq!((state.until_exit(now), active), (None, [false, true]));
    }

    #[test]
    fn the_countdown_begins_again_as_the_last_session_ends() {
        let (mut state, [_, second]) = seen();
        state.register(&second).waiting = true;
        let now = IDLE_TIMEOUT * 3;
        state.end(&second, now);
        let left = [now, now + IDLE_TIMEOUT].map(|now| state.until_exit(now));
        assert_eq!(left, [IDLE_TIMEOUT, Duration::ZERO].map(Some));
    }
}
