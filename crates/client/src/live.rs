//! A local name identifies a registration in one worktree. Only its random
//! session ID crosses the service boundary. The owner-only checkpoint keeps
//! enough information to verify and reopen the same checkout after a crash.
use crate::{Action, args::Labels, git_setup, state::State, trace::Trace};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use substate_client::behavior::{Link, Tracker};
use substate_observation::{HunkFingerprint, LiveObserver, Worktree, new_report_id, random_id};
use substate_protocol::{
    Advice, Audience, Doing, MachineId, PersonId, Registration, ReportId, Scope, Service,
    SessionId, Surface, Tool, ToolSession, WorkingSet, diagnostics::Event, keys,
};

const RETRY: Duration = Duration::from_secs(3);

pub(super) fn unique_id() -> Result<String, &'static str> {
    random_id().ok_or("cannot generate local identity")
}

/// A rebuilt container has lost its checkpoint. The run it belongs to still
/// names the same registration, so it never waits behind its own old one.
fn cloud_id(run: &str, root: &Path, name: &SessionId) -> String {
    let mut input = ring::digest::Context::new(&ring::digest::SHA256);
    for part in [
        run.as_bytes(),
        root.as_os_str().as_encoded_bytes(),
        name.0.as_bytes(),
    ] {
        input.update(part);
        input.update(&[0]);
    }
    let digest = input.finish();
    let id = digest.as_ref().first_chunk().copied().unwrap_or_default();
    format!("{:032x}", u128::from_be_bytes(id))
}

/// What the service answered to a registration's own call.
pub enum Answer {
    Reported {
        report: ReportId,
        rescan: bool,
        position: Result<u64, &'static str>,
    },
    Ended(Result<(), &'static str>),
    Probed(Result<(), &'static str>),
}

/// How a registration calls the service. A call made on another thread
/// gives None here, and its answer comes later to `Live::answer`.
pub trait Ask {
    /// Whether the registration has a call out. Its next one waits for
    /// it, which keeps its calls in order.
    fn busy(&self, actor: &Registration) -> bool;

    fn ask<T>(
        &mut self,
        actor: &Registration,
        call: impl FnOnce(&mut dyn Service, &Registration) -> T + Send + 'static,
        answer: impl FnOnce(T) -> Answer + Clone + Send + 'static,
    ) -> Option<Answer>;
}

/// What a command says of its session, besides what it does. None says
/// nothing of it, and an empty text clears it.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Said {
    /// Its name in the tool that runs it.
    pub title: Option<String>,
    /// The agent that acts as it, if its tool says.
    pub agent: Option<String>,
    /// Where that agent's tool runs, if it says.
    pub surface: Option<Surface>,
    /// The session's ID on that tool's website, if it has one.
    pub remote: Option<String>,
    /// What it does next or waits for.
    pub doing: Option<String>,
    /// That it waits for its person, and `doing` is for what.
    pub needs_you: bool,
}

impl Said {
    /// Takes the line a command says, if it says one.
    pub fn says(&mut self, line: Option<Line>) {
        if let Some(Line { text, needs_you }) = line {
            (self.doing, self.needs_you) = (Some(text), needs_you);
        }
    }
}

/// What `--doing` says of a session, or `--needs-you`.
#[derive(Clone)]
pub struct Line {
    pub text: String,
    pub needs_you: bool,
}

/// The tool of an agent, as `identity::agent` names it: the Claude Code and
/// the Codex session, a slash between. With both, one runs in the other, and
/// which can't be told.
fn tool(agent: Option<&str>) -> Option<(Tool, &str)> {
    match agent?.split_once('/')? {
        (id, "") if !id.is_empty() => Some((Tool::ClaudeCode, id)),
        ("", id) if !id.is_empty() => Some((Tool::Codex, id)),
        _ => None,
    }
}

/// What opens an agent's session in its tool, if anything does.
fn tool_session(
    agent: Option<&str>,
    surface: Option<Surface>,
    remote: Option<&str>,
) -> Option<ToolSession> {
    let (_, id) = tool(agent)?;
    let word = |id: &&str| substate_protocol::validate_session_name(id).is_ok();
    Some(id).filter(word)?;
    Some(ToolSession {
        id: id.to_owned(),
        surface: surface?,
        remote: remote.filter(word).map(str::to_owned),
    })
}

/// The time, in Unix seconds.
fn today() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |since| since.as_secs())
}

#[derive(Serialize, Deserialize)]
pub struct Binding {
    pub actor: Registration,
    pub(super) root: PathBuf,
    /// A random ID the sessions at `root` share, which says nothing of it.
    #[serde(default)]
    checkout: Option<String>,
    /// The agent that started or last listened as this session, if its tool says.
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    surface: Option<Surface>,
    #[serde(default)]
    remote: Option<String>,
    ending: Option<ReportId>,
    #[serde(default)]
    labels: Labels,
    // The session's name in the tool that runs it, which goes before one
    // given at start: it is what the person sees, and it follows renames.
    #[serde(default)]
    tool_title: Option<String>,
    #[serde(default)]
    doing: Option<Doing>,
    // The branch it was on when it said so.
    #[serde(default)]
    doing_on: Option<String>,
    // Only the affected binding gets a new ID when a shared snapshot is
    // relabelled. Retain the same ID on retries, even across idle periods.
    #[serde(skip)]
    revision: Option<(ReportId, ReportId)>,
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
    // The report out. One sent before the session went away or the stream
    // asked for fresh reports is out of date when it answers.
    reporting: Option<ReportId>,
    retry: Duration,
    disconnected: bool,
    watching: bool,
    // The branch it was still seen on when it said what it is doing on
    // another, until it is seen there.
    before: Option<String>,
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
            self.relabelled(tree)?;
            self.labels = next;
        }
        Ok(())
    }

    /// Take what a command said of the session.
    fn said(&mut self, said: Said, tree: Option<&Tree>) -> Result<(), &'static str> {
        let filled = |text: String| (!text.is_empty()).then_some(text);
        let title = said.title.map_or_else(|| self.tool_title.clone(), filled);
        let doing = said.doing.map_or_else(
            || self.doing.clone(),
            |text| {
                // The last observation can be from before a switch just made.
                self.doing_on = substate_observation::branch(&self.root).ok().flatten();
                self.run.before = tree
                    .and_then(|tree| tree.last.as_ref()?.branch.clone())
                    .filter(|seen| self.doing_on.as_ref() != Some(seen));
                filled(text).map(|text| Doing {
                    text,
                    at: today(),
                    needs_you: said.needs_you,
                    past: false,
                })
            },
        );
        let (agent, surface, remote) = match said.agent {
            Some(agent) => (Some(agent), said.surface, said.remote),
            None => (self.agent.clone(), self.surface, self.remote.clone()),
        };
        let texts = title.iter().chain(doing.iter().map(|d| &d.text));
        for text in texts {
            substate_protocol::validate_task_title(text)?;
        }
        let shown = title != self.tool_title
            || doing != self.doing
            || tool(agent.as_deref()) != tool(self.agent.as_deref())
            || surface != self.surface
            || remote != self.remote;
        if shown && let Some(tree) = tree {
            self.relabelled(tree)?;
        }
        (self.tool_title, self.doing) = (title, doing);
        (self.agent, self.surface, self.remote) = (agent, surface, remote);
        Ok(())
    }

    /// What the session said it is doing is old: it has moved on since.
    /// True if that is news.
    fn moved_on(&mut self, tree: Option<&Tree>) -> bool {
        let Some(doing) = self.doing.as_mut().filter(|doing| !doing.past) else {
            return false;
        };
        doing.past = true;
        // Without an ID for a report of its own, the next one says it.
        let _ = tree.map(|tree| self.relabelled(tree));
        true
    }

    /// Whether the worktree has gone to another branch since the session said
    /// what it is doing. It can be seen on the one before for a moment after
    /// a switch, and a rebase is on none for a while: neither says so.
    fn switched(&mut self, seen: Option<&str>) -> bool {
        let (Some(on), Some(seen)) = (&self.doing_on, seen) else {
            return false;
        };
        if on == seen {
            self.run.before = None;
            return false;
        }
        self.run.before.as_deref() != Some(seen)
    }

    /// What the session said it is doing, once that is old.
    pub fn old_line(&self) -> Option<&str> {
        let doing = self.doing.as_ref().filter(|doing| doing.past)?;
        Some(&doing.text)
    }

    /// The labels are about to change, so what was observed is reported again.
    fn relabelled(&mut self, tree: &Tree) -> Result<(), &'static str> {
        self.revision = match &tree.last {
            Some(work) => Some((
                work.report.clone(),
                new_report_id().map_err(|_| "cannot generate report ID")?,
            )),
            None => None,
        };
        self.run.retry = Duration::ZERO;
        self.run.published = None;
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
        report.checkout.clone_from(&self.checkout);
        if matches!(self.actor.scope.audience, Audience::Personal(_)) {
            report.task_title = self
                .tool_title
                .clone()
                .or_else(|| self.labels.task_title.clone());
            report.doing.clone_from(&self.doing);
            report.tool = tool(self.agent.as_deref()).map(|(tool, _)| tool);
            report.tool_session =
                tool_session(self.agent.as_deref(), self.surface, self.remote.as_deref());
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
            report.doing = None;
            report.tool = None;
            report.tool_session = None;
        }
        Some(report)
    }

    fn publish(
        &mut self,
        calls: &mut impl Ask,
        report: WorkingSet,
        rescan: bool,
    ) -> Option<Answer> {
        let submitted = report.report.clone();
        self.run.reporting = Some(submitted.clone());
        calls.ask(
            &self.actor,
            move |service, actor| service.report(actor, report),
            move |position| Answer::Reported {
                report: submitted,
                rescan,
                position,
            },
        )
    }

    /// Act on what the service answered. True once the registration has
    /// ended.
    fn answered(
        &mut self,
        answer: Answer,
        tree: Option<&Tree>,
        trace: &mut Trace,
        id: &SessionId,
        now: Duration,
    ) -> bool {
        let reconnect = self.offline();
        let ok = match answer {
            Answer::Ended(Ok(())) => return true,
            Answer::Ended(Err(_)) => false,
            Answer::Reported {
                report,
                rescan,
                position,
            } => {
                if self.run.reporting.take_if(|out| *out == report).is_none() {
                    return false;
                }
                if let Ok(pos) = position {
                    self.run.published = Some(report);
                    if std::mem::take(&mut self.run.recovering) || rescan {
                        trace.event(Event::Rescan, now, Some(id), pos);
                        trace.event(Event::Recovered, now, Some(id), pos);
                    } else {
                        trace.event(Event::Changed, now, Some(id), pos);
                    }
                }
                position.is_ok()
            }
            // A probe of a session that has since gone away is out of date.
            Answer::Probed(_) if !self.run.watching => return false,
            Answer::Probed(result) => result.is_ok(),
        };
        self.connection(ok, now, trace, id);
        if reconnect
            && ok
            && let Some(tree) = tree
        {
            let _ = tree.observer.request_rescan();
        }
        false
    }

    // No registration, activity evidence, renewals or private wake data.
    pub fn worktree_session(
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

    /// The session of a worktree that has exactly one.
    pub fn only_session(
        state: &State,
        (root, repository): &(PathBuf, substate_protocol::RepositoryId),
    ) -> Option<SessionId> {
        let mut here = state
            .sessions
            .values()
            .filter_map(|s| s.binding.as_ref())
            .filter(|b| !b.ending() && &b.root == root && &b.actor.scope.repository == repository);
        let only = here.next()?;
        here.next().is_none().then(|| only.actor.session.clone())
    }

    /// The session a command that names none means: the checkout's, unless
    /// another agent is at work as that one. Then it is the agent's own.
    pub fn own<'a>(
        state: &State,
        checkout: &'a SessionId,
        own: &'a SessionId,
        agent: &str,
        now: Duration,
    ) -> &'a SessionId {
        let begun = |id| {
            let session = state.sessions.get(id)?;
            let binding = session.binding.as_ref().filter(|b| !b.ending())?;
            Some((session, binding))
        };
        let taken = begun(checkout).is_some_and(|(session, binding)| {
            session.active(now) && binding.agent.as_deref().is_some_and(|a| a != agent)
        });
        if taken || begun(own).is_some() {
            own
        } else {
            checkout
        }
    }

    /// The other agents' sessions at work in this one's checkout: the name
    /// and title of each.
    pub fn beside(state: &State, id: &SessionId, now: Duration) -> Vec<(String, Option<String>)> {
        let Some(mine) = state.sessions.get(id).and_then(|s| s.binding.as_ref()) else {
            return vec![];
        };
        let sessions = state.sessions.iter().filter(|(_, s)| s.active(now));
        sessions
            .filter_map(|(other, s)| Some((other, s.binding.as_ref()?)))
            .filter(|(other, b)| *other != id && !b.ending() && b.root == mine.root)
            .filter(|(_, b)| b.agent.is_none() || b.agent != mine.agent)
            .map(|(other, b)| (other.0.clone(), b.title().map(str::to_owned)))
            .collect()
    }

    /// The tool's own name for the session goes before the one given.
    fn title(&self) -> Option<&str> {
        let given = self.labels.task_title.as_deref();
        self.tool_title
            .as_deref()
            .or(given)
            .filter(|t| !t.is_empty())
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

    fn finish(
        &mut self,
        id: &SessionId,
        calls: &mut impl Ask,
        trace: &mut Trace,
        now: Duration,
    ) -> bool {
        if now < self.run.retry || calls.busy(&self.actor) {
            return false;
        }
        // End atomically retires the working set and the watches.
        // Any subsequent report would reactivate this actor.
        let end = calls.ask(
            &self.actor,
            |service, actor| service.keys(actor, keys::Operation::End).map(drop),
            Answer::Ended,
        );
        end.is_some_and(|answer| self.answered(answer, None, trace, id, now))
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

impl Live {
    /// Every worktree as it last reported itself, and those that just did.
    pub fn worktrees(&self) -> (Vec<Worktree>, BTreeSet<PathBuf>) {
        let reported = self
            .trees
            .iter()
            .filter_map(|(root, tree)| Some((root, tree, tree.last.as_ref()?)));
        let changed = reported.clone().filter(|(_, tree, _)| tree.changed);
        let changed = changed.map(|(root, ..)| root.clone()).collect();
        let worktrees = reported.map(|(root, tree, work)| Worktree {
            root: root.clone(),
            base: work.base.clone(),
            head: tree.observer.fingerprints().head().to_owned(),
            branch: work.branch.clone(),
        });
        (worktrees.collect(), changed)
    }

    /// What the worktree at `root` last reported.
    pub fn work(&self, root: &Path) -> Option<&WorkingSet> {
        self.trees.get(root)?.last.as_ref()
    }

    /// The branch the worktree at `root` last reported.
    pub fn branch(&self, root: &std::path::Path) -> Option<&str> {
        self.work(root)?.branch.as_deref()
    }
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
                b.run.reporting = None;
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
            // One listener can wait for sessions in several worktrees of the
            // repository, and an agent can speak for any of its sessions.
            // Anything else acts from the session's own worktree.
            if binding.root != root && !action.anywhere() {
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
            let root = binding.root.clone();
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
            session: SessionId(match &state.run {
                Some(run) => cloud_id(run, &root, id),
                None => unique_id()?,
            }),
            scope: scope.clone(),
            person,
            machine: MachineId("local".into()),
        };
        self.open(&root, &scope)?;
        let mut here = state.sessions.values().filter_map(|s| s.binding.as_ref());
        let checkout = match here.find(|b| b.root == root).map(|b| &b.checkout) {
            Some(Some(id)) => id.clone(),
            _ => unique_id()?,
        };
        let mut binding = Binding {
            actor,
            root,
            checkout: Some(checkout),
            agent: None,
            surface: None,
            remote: None,
            ending: None,
            labels: Labels::default(),
            tool_title: None,
            doing: None,
            doing_on: None,
            revision: None,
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

    /// Take what a command said of a session.
    pub fn said(&self, state: &mut State, id: &SessionId, said: Said) -> Result<(), &'static str> {
        match state.sessions.get_mut(id).and_then(|s| s.binding.as_mut()) {
            Some(b) if !b.ending() => b.said(said, self.trees.get(&b.root)),
            _ => Ok(()),
        }
    }

    /// The session has been told something: what it said before is old,
    /// but for what it waits on its person for, which no wake answers.
    pub fn told(&self, binding: &mut Binding) {
        if binding.doing.as_ref().is_none_or(|doing| !doing.needs_you) {
            binding.moved_on(self.trees.get(&binding.root));
        }
    }

    /// Give sessions saved before checkouts had IDs theirs.
    pub fn identify(state: &mut State) -> Result<(), &'static str> {
        let mut ids = BTreeMap::<PathBuf, String>::new();
        let bindings = || state.sessions.values().filter_map(|s| s.binding.as_ref());
        for b in bindings() {
            if let Some(id) = &b.checkout {
                ids.insert(b.root.clone(), id.clone());
            }
        }
        for b in state
            .sessions
            .values_mut()
            .filter_map(|s| s.binding.as_mut())
        {
            if b.checkout.is_none() {
                let id = match ids.get(&b.root) {
                    Some(id) => id.clone(),
                    None => unique_id()?,
                };
                ids.insert(b.root.clone(), id.clone());
                b.checkout = Some(id);
            }
        }
        Ok(())
    }

    pub fn forget_titles(&self, state: &mut State) -> Result<(), &'static str> {
        let ids: Vec<_> = state.sessions.keys().cloned().collect();
        ids.iter().try_for_each(|id| {
            let nothing = Said {
                title: Some(String::new()),
                doing: Some(String::new()),
                ..Said::default()
            };
            self.said(state, id, nothing)
        })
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

    fn close(
        &mut self,
        state: &mut State,
        closed: &[SessionId],
        trace: &mut Trace,
        now: Duration,
    ) -> bool {
        if closed.is_empty() {
            return false;
        }
        for id in closed {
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

    /// Act on what the service answered later to a registration's own
    /// call. True when it ended a session.
    pub fn answer(
        &mut self,
        state: &mut State,
        registration: &SessionId,
        answer: Answer,
        trace: &mut Trace,
        now: Duration,
    ) -> bool {
        let Some((id, b)) = state.sessions.iter_mut().find_map(|(id, session)| {
            let b = session.binding.as_mut()?;
            (&b.actor.session == registration).then_some((id, b))
        }) else {
            return false;
        };
        if !b.answered(answer, self.trees.get(&b.root), trace, id, now) {
            return false;
        }
        let id = id.clone();
        self.close(state, &[id], trace, now)
    }

    /// Observe only active registrations. Neither server polling nor one
    /// session's wait is evidence for any other session.
    pub fn tick(
        &mut self,
        state: &mut State,
        calls: &mut impl Ask,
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
                if b.finish(id, calls, trace, now) {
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
            if b.switched(work.branch.as_deref()) {
                dirty |= b.moved_on(Some(tree));
            }
            // Initial reads, shared checkout changes and reconciliation
            // after a gap cannot be attributed to an individual agent.
            if tree.changed && b.ready() && roots[&b.root] == 1 && !tree.gap && !b.offline() {
                session.seen = Some(now);
                dirty = true;
                let fingerprints = tree.observer.fingerprints();
                for (link, event) in b.run.tracker.observe_with(work, |base, path, lines| {
                    fingerprints.get(base, path, lines)
                }) {
                    trace.linked(event, now, Some(id), link);
                }
            }
            if now < b.run.retry || calls.busy(&b.actor) {
                continue;
            }
            let answer =
                if let Some(report) = b.pending_report(work, tree.default_name.as_deref(), id) {
                    let rescan = tree.observer.last_was_recovery();
                    b.publish(calls, report, rescan)
                } else if b.offline() {
                    // Probe only after a failed exchange. A healthy connection
                    // never needs a timer to check for work.
                    let after = session.cursor;
                    calls.ask(
                        &b.actor,
                        move |service, actor| service.wait(actor, after).map(drop),
                        Answer::Probed,
                    )
                } else {
                    continue;
                };
            if let Some(answer) = answer {
                b.answered(answer, Some(tree), trace, id, now);
            }
        }
        closed.extend(self.rejected.keys().cloned());
        self.close(state, &closed, trace, now) || dirty
    }
}

#[cfg(test)]
fn bound(
    fixture: &substate_client::fixture::Scenario,
    revision: Option<(ReportId, ReportId)>,
) -> Binding {
    Binding {
        actor: fixture.actor(&fixture.sessions[0]).unwrap(),
        root: PathBuf::new(),
        checkout: Some("c".repeat(32)),
        agent: None,
        surface: None,
        remote: None,
        ending: None,
        labels: Labels {
            task_title: Some("Personal title".into()),
            repository_name: Some("private-name".into()),
        },
        tool_title: None,
        doing: None,
        doing_on: None,
        revision,
        run: Activity::default(),
    }
}

/// One that says these, one after another.
#[cfg(test)]
fn saying(said: impl IntoIterator<Item = Said>) -> Binding {
    let mut binding = bound(&substate_client::fixture::Scenario::login(), None);
    for said in said {
        binding.said(said, None).unwrap();
    }
    binding
}

/// What it reports of the scenario's first work.
#[cfg(test)]
fn reported(binding: &Binding) -> WorkingSet {
    let work = &substate_client::fixture::Scenario::login().steps[0].work;
    let report = binding.pending_report(work, None, &SessionId("login".into()));
    report.unwrap()
}

#[cfg(test)]
fn doing(text: &str) -> Said {
    Said {
        doing: Some(text.into()),
        ..Said::default()
    }
}

/// Said from this agent, `CLAUDE/CODEX`, in this surface.
#[cfg(test)]
fn by(agent: &str, surface: impl Into<Option<Surface>>) -> Said {
    Said {
        agent: Some(agent.into()),
        surface: surface.into(),
        ..Said::default()
    }
}

#[test]
fn what_a_session_is_doing_stays_until_it_says_otherwise() {
    let first = Said {
        agent: Some("a/".into()),
        ..doing("Fix the test")
    };
    let report = reported(&saying([first, Said::default()]));
    assert_eq!(report.doing.unwrap().text, "Fix the test");
    assert_eq!(report.tool, Some(Tool::ClaudeCode));
}

/// Said as it stops until its person chooses a colour.
#[cfg(test)]
fn needs_a_colour() -> Said {
    Said {
        needs_you: true,
        ..doing("Choose a colour")
    }
}

#[test]
fn what_a_session_needs_from_its_person_stands_until_it_says_otherwise() {
    let report = reported(&saying([needs_a_colour(), Said::default()]));
    assert!(report.doing.unwrap().needs_you);
}

#[test]
fn another_line_ends_what_a_session_needs_from_its_person() {
    let report = reported(&saying([needs_a_colour(), doing("Paint it")]));
    assert!(!report.doing.unwrap().needs_you);
}

#[test]
fn what_a_session_is_doing_is_taken_back_by_an_empty_line() {
    let report = reported(&saying([doing("Fix the test"), doing("")]));
    assert_eq!(report.doing, None);
}

#[test]
fn one_agent_in_another_names_no_tool() {
    // Codex in Claude Code, or the other way round: which can't be told.
    assert_eq!(
        reported(&saying([by("a/", None), by("a/b", None)])).tool,
        None
    );
}

/// One that said it was fixing the test, and has moved on.
#[cfg(test)]
fn moved() -> Binding {
    let mut binding = saying([doing("Fix the test")]);
    binding.moved_on(None);
    binding
}

#[test]
fn what_a_session_is_doing_goes_old_once_as_it_moves_on() {
    let mut binding = saying([doing("Fix the test")]);
    let before = binding.old_line().is_some();
    let moved = [(); 2].map(|()| binding.moved_on(None));
    assert_eq!((before, moved), (false, [true, false]));
    assert_eq!(binding.old_line(), Some("Fix the test"));
}

#[test]
fn a_session_that_said_nothing_has_nothing_to_go_old() {
    assert!(!saying([]).moved_on(None));
}

#[test]
fn only_a_new_line_replaces_an_old_one() {
    // Listening again without one doesn't make the old one true.
    for (said, old) in [
        (Said::default(), Some("Fix the test")),
        (doing("Land it"), None),
    ] {
        let mut binding = moved();
        binding.said(said, None).unwrap();
        assert_eq!(binding.old_line(), old);
    }
}

#[test]
fn a_session_switches_only_as_it_goes_on_to_another_branch() {
    let mut binding = saying([doing("Land it")]);
    binding.doing_on = Some("fix".into());
    binding.run.before = Some("main".into());
    // Still seen on the branch before, there, in a rebase, and gone on.
    let seen = [Some("main"), Some("fix"), None, Some("next")];
    let switched = seen.map(|branch| binding.switched(branch));
    assert_eq!(switched, [false, false, false, true]);
}

/// One whose first work is reported under another ID, and that work.
#[cfg(test)]
fn renamed() -> (Binding, WorkingSet) {
    let fixture = substate_client::fixture::Scenario::login();
    let work = fixture.steps[0].work.clone();
    let revision = (work.report.clone(), ReportId("renamed".into()));
    (bound(&fixture, Some(revision)), work)
}

#[test]
fn a_retry_reports_the_same_until_it_is_published() {
    let (mut binding, work) = renamed();
    let [first, retry] = [(); 2].map(|()| reported(&binding));
    binding.run.published = Some(first.report.clone());
    let published = binding.pending_report(&work, None, &SessionId("login".into()));
    assert_eq!(first.report.0, "renamed");
    assert_eq!(first.session_name.as_deref(), Some("login"));
    assert_eq!(first.checkout, binding.checkout);
    assert_eq!((retry, published), (first, None));
}

#[test]
fn a_tools_own_name_for_a_session_goes_before_the_given_one() {
    let named = |title: &str| Said {
        title: Some(title.into()),
        ..Said::default()
    };
    let given = [
        ("Name in the tool", "Name in the tool"),
        ("", "Personal title"),
    ];
    for (then, title) in given {
        let binding = saying([named("Name in the tool"), named(then)]);
        assert_eq!(reported(&binding).task_title.as_deref(), Some(title));
    }
}

/// What it reports of this work to a public repository.
#[cfg(test)]
fn public(mut binding: Binding, work: &WorkingSet) -> WorkingSet {
    binding.actor.scope.audience = Audience::PublicUpstream;
    let name = SessionId("login".into());
    let report = binding.pending_report(work, Some("owner/repo"), &name);
    report.unwrap()
}

#[test]
fn nothing_personal_is_reported_to_a_public_scope() {
    let (mut binding, work) = renamed();
    let work = WorkingSet {
        report: ReportId("new-observation".into()),
        task_title: Some("private title".into()),
        repository_name: Some("another-name".into()),
        ..work
    };
    let said = Said {
        title: Some("Name in the tool".into()),
        doing: Some("private".into()),
        ..by("a/", Surface::App)
    };
    binding.said(said, None).unwrap();
    let public = public(binding, &work);
    assert_eq!(public.report, work.report);
    assert!(public.task_title.is_none() && public.repository_name.is_none());
    assert!(
        public.session_name.is_none()
            && public.doing.is_none()
            && public.tool.is_none()
            && public.tool_session.is_none()
    );
}

#[test]
fn a_session_opens_where_its_latest_agent_runs() {
    use Surface::{App, Terminal};
    // Neither where its tool doesn't say, nor what isn't one shell word.
    for (latest, expected) in [
        (Said::default(), Some(("a", App))),
        (by("/b", Terminal), Some(("b", Terminal))),
        (by("a/", None), None),
        (by("a;b/", Terminal), None),
        (by("a/b", App), None),
    ] {
        let opens = reported(&saying([by("a/", App), latest])).tool_session;
        let expected = expected.map(|(id, surface)| (id.to_owned(), surface));
        assert_eq!(opens.map(|open| (open.id, open.surface)), expected);
    }
}

#[test]
fn a_session_opens_anywhere_while_its_tool_has_it_on_its_website() {
    let on = |remote: &str| Said {
        remote: Some(remote.into()),
        ..by("a/", Surface::App)
    };
    // A command run outside the tool says nothing of it.
    for (latest, expected) in [
        (Said::default(), Some("session_1")),
        (by("a/", Surface::App), None),
        (on("a/../b"), None),
    ] {
        let opens = reported(&saying([on("session_1"), latest])).tool_session;
        assert_eq!(opens.unwrap().remote.as_deref(), expected);
    }
}

/// How a peer's edits to `FILE` show in a checkout with this work.
#[cfg(test)]
fn marked(own: &WorkingSet, peer: &WorkingSet) -> (Vec<Vec<[u32; 2]>>, usize) {
    let mut view = crate::FileView::default();
    view.include(own, peer, substate_testkit::FILE);
    (view.ranges, view.unplaced)
}

#[test]
fn a_peers_lines_are_placed_in_a_file_unchanged_from_a_common_base() {
    use substate_testkit::{editing, work};
    let peer = editing(3..=5);
    assert_eq!(marked(&work(), &peer), (vec![vec![[3, 5]]], 0));
    assert_eq!(marked(&work(), &work()), (vec![], 0));
}

#[test]
fn a_peers_lines_are_only_counted_where_they_cannot_be_placed() {
    use substate_testkit::{Unknown, Work, editing, work};
    for (own, peer) in [
        (editing(Unknown), editing(3..=5)),
        (work().on("another"), editing(3..=5)),
        (work(), editing(Unknown)),
    ] {
        assert_eq!(marked(&own, &peer), (vec![], 1));
    }
}

#[test]
fn a_cloud_registration_is_the_same_only_for_its_run_checkout_and_name() {
    let id = |run, root, name: &str| cloud_id(run, Path::new(root), &SessionId(name.into()));
    let first = id("run-1", "/repo", "login");
    assert_eq!(first, id("run-1", "/repo", "login"));
    assert_eq!(first.len(), 32);
    for other in [
        id("run-2", "/repo", "login"),
        id("run-1", "/linked", "login"),
        id("run-1", "/repo", "billing"),
        id("run-1/", "repo", "login"),
    ] {
        assert_ne!(first, other);
    }
}
