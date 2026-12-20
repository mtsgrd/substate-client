//! A local name identifies a registration in one worktree. Only its random
//! session ID crosses the service boundary. The owner-only checkpoint keeps
//! enough information to verify and reopen the same checkout after a crash.
use crate::{Action, args::Labels, git_setup, state::State, trace::Trace};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use substate_client::behavior::{Link, Tracker};
use substate_observation::{HunkFingerprint, LiveObserver, new_report_id};
use substate_protocol::{
    Advice, Audience, MachineId, PersonId, Registration, ReportId, Scope, Service, SessionId,
    WorkingSet, diagnostics::Event, keys,
};

const RETRY: Duration = Duration::from_secs(3);

pub(super) fn unique_id() -> Result<String, &'static str> {
    let mut bytes = [0; 16];
    getrandom04::fill(&mut bytes).map_err(|_| "cannot generate local identity")?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[derive(Serialize, Deserialize)]
pub struct Binding {
    pub actor: Registration,
    pub(super) root: PathBuf,
    ending: Option<ReportId>,
    #[serde(default)]
    labels: Labels,
    // Only the affected binding gets a new ID when a shared snapshot is
    // relabelled. Retain the same ID on retries, even across idle periods.
    #[serde(skip)]
    revision: Option<(ReportId, ReportId)>,
    // Used only to schedule renewals. The service decides who owns each lease.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    terms: BTreeMap<String, u64>,
    #[serde(skip)]
    run: Activity,
}

#[derive(Default)]
struct Activity {
    tracker: Tracker<HunkFingerprint>,
    // Only a new registration can be discarded on a failed first scan.
    // Restored sessions and later gaps must retain their identity and cursor.
    starting: bool,
    recovering: bool,
    published: Option<ReportId>,
    retry: Duration,
    renew_at: Duration,
    disconnected: bool,
    watching: bool,
}

impl Binding {
    fn update_labels(&mut self, action: &Action, tree: &Tree) -> Result<(), &'static str> {
        let Action::StartWith(update) = action else {
            return Ok(());
        };
        let mut next = self.labels.clone();
        if let Some(title) = &update.task_title {
            next.task_title = (!title.is_empty()).then(|| title.clone());
        }
        if let Some(name) = &update.repository_name {
            next.repository_name = Some(name.clone());
        }
        if next != self.labels {
            self.revision = match &tree.last {
                Some(work) => Some((
                    work.report.clone(),
                    new_report_id().map_err(|_| "cannot generate report ID")?,
                )),
                None => None,
            };
            self.labels = next;
            self.run.retry = Duration::ZERO;
            self.run.published = None;
        }
        Ok(())
    }

    fn report_id<'a>(&'a self, work: &'a WorkingSet) -> &'a ReportId {
        match &self.revision {
            Some((original, id)) if original == &work.report => id,
            _ => &work.report,
        }
    }

    // Worktrees can have several registrations. Keep the observer snapshot
    // untouched and apply presentation data only to the personal copy.
    fn pending_report(
        &self,
        work: &WorkingSet,
        default_name: Option<&str>,
        name: &SessionId,
    ) -> Option<WorkingSet> {
        let report_id = self.report_id(work);
        if self.run.published.as_ref() == Some(report_id) {
            return None;
        }
        let mut report = work.clone();
        report.report.clone_from(report_id);
        if matches!(self.actor.scope.audience, Audience::Personal(_)) {
            report.task_title.clone_from(&self.labels.task_title);
            // The name given at start, for commands on the personal dashboard.
            report.session_name = substate_protocol::validate_session_name(&name.0)
                .is_ok()
                .then(|| name.0.clone());
            report.repository_name = self
                .labels
                .repository_name
                .as_deref()
                .or(default_name)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        } else {
            report.repository_name = None;
            report.task_title = None;
            report.session_name = None;
        }
        Some(report)
    }

    fn publish(
        &mut self,
        service: &mut impl Service,
        report: WorkingSet,
        rescan: bool,
        trace: &mut Trace,
        id: &SessionId,
        now: Duration,
    ) -> Result<(), &'static str> {
        let submitted = report.report.clone();
        let pos = service.report(&self.actor, report)?;
        self.run.published = Some(submitted);
        if std::mem::take(&mut self.run.recovering) || rescan {
            trace.event(Event::Rescan, now, Some(id), pos);
            trace.event(Event::Recovered, now, Some(id), pos);
        } else {
            trace.event(Event::Changed, now, Some(id), pos);
        }
        Ok(())
    }

    // No registration, activity evidence, renewals or private wake data.
    pub fn public_session(
        state: &State,
        id: &SessionId,
        (root, repository): &(PathBuf, substate_protocol::RepositoryId),
    ) -> Result<SessionId, &'static str> {
        let binding = state
            .sessions
            .get(id)
            .and_then(|s| s.binding.as_ref())
            .filter(|b| !b.ending())
            .ok_or("expected an existing registration in this worktree")?;
        if &binding.root != root || &binding.actor.scope.repository != repository {
            return Err("session is registered in another worktree");
        }
        Ok(binding.actor.session.clone())
    }

    pub fn recover(&mut self) {
        self.run.recovering = true;
    }

    pub fn ending(&self) -> bool {
        self.ending.is_some()
    }

    pub fn ready(&self) -> bool {
        self.run.published.is_some()
    }

    pub fn offline(&self) -> bool {
        self.run.disconnected
    }

    pub fn track(&mut self, record: &keys::Record) {
        let Some(key) = record.key.strip_prefix("lease/") else {
            return;
        };
        if record.holders.contains(&self.actor.session)
            || record.queue.contains(&self.actor.session)
        {
            if self.terms.insert(key.to_owned(), record.term) != Some(record.term) {
                self.run.renew_at = Duration::ZERO;
            }
        } else {
            self.terms.remove(key);
        }
    }

    pub fn renew_at(&self) -> Option<Duration> {
        (!self.terms.is_empty()).then_some(self.run.renew_at)
    }

    // Only call for a command from this session, its own live waiter, or a
    // newly observed edit attributable to this session. A heartbeat, a
    // rescan or a persisted "seen" timestamp is never a reason to renew.
    pub fn renew(&mut self, service: &mut impl Service, now: Duration, waiting: &BTreeSet<String>) {
        let Some(term) = self.terms.values().min().copied() else {
            return;
        };
        let interval = Duration::from_secs(term.clamp(1, keys::MAX_TERM)) / 2;
        if let Ok(records) = service.keys(&self.actor, keys::Operation::Renew) {
            // Renew returns all current holds. Queued requests have no active
            // term yet, so keep their timers only while the caller is waiting.
            self.terms.retain(|key, _| waiting.contains(key));
            for record in &records {
                self.track(record);
            }
        }
        self.run.renew_at = now + interval;
    }

    fn finish(
        &mut self,
        id: &SessionId,
        service: &mut impl Service,
        trace: &mut Trace,
        now: Duration,
    ) -> bool {
        if now >= self.run.retry {
            // End atomically retires the working set, subscriptions and
            // leases. Any subsequent report would reactivate this actor.
            match service.keys(&self.actor, keys::Operation::End) {
                Ok(_) => return true,
                Err(_) => self.connection(false, now, trace, id),
            }
        }
        false
    }

    pub fn connection(&mut self, ok: bool, now: Duration, trace: &mut Trace, id: &SessionId) {
        let run = &mut self.run;
        if ok {
            run.retry = Duration::ZERO;
            if run.disconnected {
                trace.event(Event::Reconnected, now, Some(id), 0);
            }
        } else {
            run.retry = now + RETRY;
            if !run.disconnected {
                trace.event(Event::Disconnected, now, Some(id), 0);
            }
        }
        run.disconnected = !ok;
    }
}

struct Tree {
    observer: LiveObserver,
    default_name: Option<String>,
    last: Option<WorkingSet>,
    failure: Option<(Duration, &'static str)>,
    changed: bool,
    gap: bool,
}

impl Tree {
    fn poll(&mut self, now: Duration) {
        self.changed = false;
        self.gap = false;
        if let Some((at, _)) = &mut self.failure
            && now >= *at
        {
            let _ = self.observer.request_rescan();
            *at = now + RETRY;
        }
        match self.observer.poll() {
            Ok(Some(work)) => {
                self.gap = self.observer.last_was_recovery();
                self.changed = true;
                fn branch(work: &WorkingSet) -> Option<&str> {
                    work.git.as_ref()?.branch.as_deref()
                }
                if self.gap
                    || self
                        .last
                        .as_ref()
                        .is_none_or(|old| branch(old) != branch(&work))
                {
                    self.default_name = substate_observation::repository_name(self.observer.root());
                }
                self.last = Some(work);
                self.failure = None;
            }
            Ok(None) => {}
            Err(error) => {
                self.gap = true;
                self.failure = Some((now + RETRY, git_setup::watch_error(&error)));
            }
        }
    }
}

#[derive(Default)]
pub struct Live {
    trees: BTreeMap<PathBuf, Tree>,
    // A failed first scan must not opt the whole repository into later reads.
    opting_in: bool,
    // All clients waiting for this tick's failed starts receive the same error.
    rejected: BTreeMap<SessionId, &'static str>,
}

impl crate::FileView {
    // The viewer displays worktree coordinates. Only an unchanged viewer
    // path on the same comparison base can use the peer's base lines.
    fn include(&mut self, baseline: &WorkingSet, peer: &WorkingSet, path: &str) {
        let Some(lines) = peer.files.get(path) else {
            return;
        };
        if !baseline.files.contains_key(path)
            && !baseline.base.is_empty()
            && baseline.base == peer.base
            && let Some(lines) = lines
            && !lines.is_empty()
        {
            self.ranges
                .push(lines.iter().map(|l| [l.start.get(), l.end.get()]).collect());
        } else {
            self.unplaced += 1;
        }
    }
}

impl Live {
    // Reading the last published observation never registers a checkout,
    // advances a delivery cursor or extends the session's active lifetime.
    fn current<'a>(
        &'a self,
        session: &'a crate::state::Session,
        now: Duration,
    ) -> Option<(&'a Binding, &'a WorkingSet)> {
        let binding = session.binding.as_ref()?;
        if !session.active(now)
            || binding.ending()
            || !binding.run.watching
            || binding.run.recovering
            || binding.offline()
        {
            return None;
        }
        let tree = self.trees.get(&binding.root)?;
        let work = tree.last.as_ref()?;
        (tree.failure.is_none() && binding.run.published.as_ref() == Some(binding.report_id(work)))
            .then_some((binding, work))
    }

    pub fn changed(&self, root: &Path) -> bool {
        self.trees
            .get(root)
            .is_some_and(|tree| tree.changed || tree.gap)
    }

    pub fn file_view(
        &self,
        state: &State,
        id: &SessionId,
        path: &str,
        now: Duration,
    ) -> Result<crate::FileView, &'static str> {
        substate_protocol::validate_path(path)?;
        let (viewer, baseline) = state
            .sessions
            .get(id)
            .and_then(|session| self.current(session, now))
            .ok_or("no current worktree observation")?;
        let scope = &viewer.actor.scope;
        if state.scope.as_ref() != Some(scope)
            || !matches!(&scope.audience, Audience::Personal(person) if person == &viewer.actor.person)
        {
            return Err("expected a personal worktree registration");
        }
        let mut view = crate::FileView::default();
        let mut roots = BTreeSet::from([&viewer.root]);
        for (binding, work) in state.sessions.values().filter_map(|s| self.current(s, now)) {
            if binding.actor.scope == *scope
                && binding.actor.person == viewer.actor.person
                && roots.insert(&binding.root)
            {
                view.include(baseline, work, path);
            }
        }
        view.ranges.sort_unstable();
        Ok(view)
    }

    pub fn rejection(&self, id: &SessionId) -> Option<&'static str> {
        self.rejected.get(id).copied()
    }

    pub fn deadline(&self, state: &State, now: Duration) -> Option<Duration> {
        let retries = self
            .trees
            .values()
            .filter_map(|t| t.failure.map(|(at, _)| at));
        let timers = state.sessions.values().flat_map(|s| {
            let b = s.binding.as_ref().unwrap();
            let next = (b.run.retry > now).then_some(b.run.retry);
            [next, s.away_at().filter(|at| *at > now)]
                .into_iter()
                .flatten()
        });
        retries.chain(timers).min()
    }

    // A disconnected registration may have expired. Replaying a report ID
    // would only return its old acknowledgement. Discard the cached snapshot
    // and exclude these IDs from subscriptions until a new report succeeds.
    pub fn stale(&mut self, state: &mut State) {
        for session in state.sessions.values_mut() {
            if let Some(b) = &mut session.binding
                && b.run.watching
                && !b.ending()
            {
                b.run.published = None;
            }
        }
        for tree in self.trees.values_mut() {
            tree.last = None;
            let _ = tree.observer.request_rescan();
        }
    }

    pub fn observers(&self) -> impl Iterator<Item = &LiveObserver> {
        self.trees.values().map(|tree| &tree.observer)
    }

    fn open(&mut self, root: &Path, scope: &Scope) -> Result<(), &'static str> {
        if !self.trees.contains_key(root) {
            let observer = LiveObserver::new(root, None, false)
                .map_err(|error| git_setup::watch_error(&error))?;
            if observer.repository() != &scope.repository || observer.root() != root {
                return Err(
                    "worktree identity changed. Check `git worktree list` and retry in the intended checkout.",
                );
            }
            self.trees.insert(
                root.to_owned(),
                Tree {
                    observer,
                    default_name: None,
                    last: None,
                    failure: None,
                    changed: false,
                    gap: false,
                },
            );
        }
        Ok(())
    }

    pub fn register(
        &mut self,
        state: &mut State,
        action: &Action,
        id: &SessionId,
        dir: &Path,
    ) -> Result<(), &'static str> {
        if id.0.trim().is_empty() || id.0.len() > 128 || id.0.contains(char::is_control) {
            return Err("expected a session name of 1 to 128 bytes");
        }
        if state.scope.is_none() && !action.starts() {
            return Err("run substate start --session NAME to opt in this repository");
        }
        let (root, repository) = git_setup::discover(dir)?;
        state.check_repository(&repository)?;
        if let Some(binding) = state.sessions.get_mut(id).and_then(|s| s.binding.as_mut()) {
            if binding.root != root {
                return Err("session is registered in another worktree");
            }
            if action == &Action::End {
                if !binding.ending() {
                    binding.ending =
                        Some(new_report_id().map_err(|_| "cannot generate report ID")?);
                }
                binding.run.retry = Duration::ZERO;
                return Ok(());
            }
            if binding.ending() {
                return Err("session is still ending");
            }
            self.open(&root, &binding.actor.scope)?;
            return binding.update_labels(action, &self.trees[&root]);
        }
        if action == &Action::End {
            return Err("session is not registered");
        }
        // Remote authenticates the person, machine and repository using its
        // configuration. These local identifiers are never sent as authority.
        let person = PersonId("local".into());
        let scope = Scope {
            repository,
            audience: Audience::Personal(person.clone()),
        };
        let actor = Registration {
            session: SessionId(unique_id()?),
            scope: scope.clone(),
            person,
            machine: MachineId("local".into()),
        };
        self.open(&root, &scope)?;
        let mut binding = Binding {
            actor,
            root,
            ending: None,
            labels: Labels::default(),
            revision: None,
            terms: BTreeMap::new(),
            run: Activity {
                starting: true,
                ..Activity::default()
            },
        };
        binding.update_labels(action, &self.trees[&binding.root])?;
        self.opting_in |= state.scope.is_none();
        state.scope = Some(scope);
        state.register(id).binding = Some(binding);
        Ok(())
    }

    /// Watch what follows a printed signal. Returns what it settles about
    /// earlier ones.
    pub fn printed(
        &self,
        binding: &mut Binding,
        signal: &substate_protocol::Signal,
        link: Link,
    ) -> Vec<(Link, Event)> {
        let Some(tree) = self.trees.get(&binding.root) else {
            return vec![];
        };
        let Some(work) = &tree.last else {
            return vec![];
        };
        let fingerprints = tree.observer.fingerprints();
        let mut events =
            binding
                .run
                .tracker
                .wake_with(signal, link.correlation, work, |base, path, lines| {
                    fingerprints.get(base, path, lines)
                });
        let overlap = matches!(
            signal.advice,
            Advice::Continue | Advice::Yield | Advice::Possible
        );
        if overlap && work.files.contains_key(&signal.path) {
            let own = if work.origins.contains_key(&signal.path) {
                Event::OwnCommitted
            } else if fingerprints.dirty(&signal.path) {
                Event::OwnDirty
            } else {
                Event::OwnUnresolved
            };
            events.push((link, own));
        }
        events
    }

    fn close_sessions(
        &mut self,
        state: &mut State,
        closed: &[SessionId],
        trace: &mut Trace,
        now: Duration,
    ) -> bool {
        if closed.is_empty() && self.rejected.is_empty() {
            return false;
        }
        for id in closed.iter().chain(self.rejected.keys()) {
            trace.event(Event::WatchStop, now, Some(id), 0);
            trace.event(Event::End, now, Some(id), 0);
            state.end(id, now);
        }
        if self.opting_in && state.sessions.is_empty() {
            state.scope = None;
            self.opting_in = false;
        }
        true
    }

    /// Observe only active registrations. Neither server polling nor one
    /// session's wait is evidence for any other session.
    pub fn tick(
        &mut self,
        state: &mut State,
        service: &mut impl Service,
        trace: &mut Trace,
        now: Duration,
    ) -> bool {
        let mut dirty = false;
        let mut closed = vec![];
        let mut roots = BTreeMap::<PathBuf, usize>::new();
        for (id, session) in &mut state.sessions {
            let active = session.active(now);
            let b = session.binding.as_mut().expect("live registration");
            if b.ending() {
                if b.finish(id, service, trace, now) {
                    closed.push(id.clone());
                }
                continue;
            }
            if !active {
                if b.run.watching {
                    trace.event(Event::Away, now, Some(id), 0);
                    trace.event(Event::WatchStop, now, Some(id), 0);
                    b.run = Activity::default();
                }
                continue;
            }
            *roots.entry(b.root.clone()).or_default() += 1;
            if !b.run.watching && now >= b.run.retry {
                if self.open(&b.root, &b.actor.scope).is_err() {
                    trace.event(Event::Gap, now, Some(id), 0);
                    b.run.retry = now + RETRY;
                    continue;
                }
                b.run.watching = true;
                trace.event(Event::WatchStart, now, Some(id), 0);
            }
        }
        self.trees.retain(|root, _| roots.contains_key(root));
        self.rejected.clear();
        for tree in self.trees.values_mut() {
            tree.poll(now);
        }

        for (id, session) in &mut state.sessions {
            let b = session.binding.as_mut().unwrap();
            if b.ending() || !b.run.watching {
                continue;
            }
            let tree = &self.trees[&b.root];
            if tree.gap {
                trace.event(Event::Gap, now, Some(id), 0);
                for (link, event) in b.run.tracker.gap() {
                    trace.linked(event, now, Some(id), link);
                }
            }
            if let Some((_, error)) = tree.failure {
                if b.run.starting {
                    self.rejected.insert(id.clone(), error);
                }
                continue;
            }
            let Some(work) = &tree.last else { continue };
            b.run.starting = false;
            self.opting_in = false;
            // Initial reads, shared checkout changes and reconciliation
            // after a gap cannot be attributed to an individual agent.
            if tree.changed && b.ready() && roots[&b.root] == 1 && !tree.gap && !b.offline() {
                b.renew(service, now, &session.taking);
                session.seen = Some(now);
                dirty = true;
                let fingerprints = tree.observer.fingerprints();
                for (link, event) in b.run.tracker.observe_with(work, |base, path, lines| {
                    fingerprints.get(base, path, lines)
                }) {
                    trace.linked(event, now, Some(id), link);
                }
            }
            if now < b.run.retry {
                continue;
            }
            let reconnect = b.offline();
            let result =
                if let Some(report) = b.pending_report(work, tree.default_name.as_deref(), id) {
                    let rescan = tree.observer.last_was_recovery();
                    b.publish(service, report, rescan, trace, id, now)
                } else if reconnect {
                    // Probe only after a failed exchange. A healthy connection
                    // never needs a timer to check for work.
                    service.wait(&b.actor, session.cursor).map(|_| ())
                } else {
                    continue;
                };
            b.connection(result.is_ok(), now, trace, id);
            if reconnect && result.is_ok() {
                let _ = tree.observer.request_rescan();
            }
        }
        self.close_sessions(state, &closed, trace, now) || dirty
    }
}

#[test]
fn retry_uses_the_same_report_id_and_labels_stay_personal() {
    use substate_client::fixture::Scenario;
    let fixture = Scenario::login();
    let mut work = fixture.steps[0].work.clone();
    let mut binding = Binding {
        actor: fixture.actor(&fixture.sessions[0]).unwrap(),
        root: PathBuf::new(),
        ending: None,
        labels: Labels {
            task_title: Some("Personal title".into()),
            repository_name: Some("private-name".into()),
        },
        revision: Some((work.report.clone(), ReportId("renamed".into()))),
        terms: BTreeMap::new(),
        run: Activity::default(),
    };
    let name = SessionId("login".into());
    let report = binding.pending_report(&work, None, &name).unwrap();
    assert_eq!(report.report.0, "renamed");
    assert_eq!(report.session_name.as_deref(), Some("login"));
    assert_eq!(
        binding.pending_report(&work, None, &name),
        Some(report.clone())
    );
    binding.run.published = Some(report.report);
    assert!(binding.pending_report(&work, None, &name).is_none());
    work.report = ReportId("new-observation".into());
    work.task_title = Some("private title".into());
    work.repository_name = Some("another-name".into());
    binding.actor.scope.audience = Audience::PublicUpstream;
    let public = binding
        .pending_report(&work, Some("owner/repo"), &name)
        .unwrap();
    assert_eq!(public.report, work.report);
    assert!(public.task_title.is_none() && public.repository_name.is_none());
    assert!(public.session_name.is_none());
}

#[test]
fn file_marks_only_place_known_ranges_on_an_unchanged_common_base() {
    let mut peer = substate_client::fixture::Scenario::login().steps[0]
        .work
        .clone();
    let mut baseline = peer.clone();
    baseline.files.clear();
    let path = "src/example.rs";
    let lines = substate_protocol::Lines {
        start: 3.try_into().unwrap(),
        end: 5.try_into().unwrap(),
    };
    peer.files.insert(path.into(), Some(vec![lines]));
    let mut view = crate::FileView::default();
    view.include(&baseline, &peer, "other.rs");
    assert_eq!(view, crate::FileView::default());
    view.include(&baseline, &peer, path);
    assert_eq!(view.ranges, vec![vec![[3, 5]]]);
    baseline.files.insert(path.into(), None);
    view.include(&baseline, &peer, path);
    baseline.files.clear();
    baseline.base.push('x');
    view.include(&baseline, &peer, path);
    baseline.base.clone_from(&peer.base);
    peer.files.insert(path.into(), None);
    view.include(&baseline, &peer, path);
    assert_eq!(view.unplaced, 3);
    assert_eq!(view.ranges.len(), 1);
}
