//! Turn local diagnostics into counts, each with its denominator. An outcome
//! nobody observed is printed as unknown, never as success, and a number the
//! recording daemon did not yet collect is "not recorded", never zero.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter};
use substate_protocol::diagnostics::{BUCKETS, Counter, Diagnostic, Event, Mode, Timing, Totals};

/// One daemon run by its start time. An export of a live daemon has none, so
/// each such file counts as a run of its own.
type Run = (u64, usize);
const OUTCOMES: [Event; 4] = [
    Event::Moved,
    Event::EditedAgain,
    Event::Unknown,
    Event::Superseded,
];

const OVERLAP_EVIDENCE: &[(&str, Counter)] = &[
    ("... suppressed: one shared commit", Counter::SharedHistory),
    (
        "... suppressed: verified cherry-pick",
        Counter::SharedCherryPick,
    ),
    (
        "... warned: two different commits",
        Counter::IndependentCommits,
    ),
    ("... warned: dirty or unattributed", Counter::Unattributed),
    ("... warned: no common line evidence", Counter::Incomparable),
];

type Agent = (Run, u64);

#[derive(Clone, Copy)]
struct Row {
    run: Run,
    d: Diagnostic,
}

impl Row {
    fn agent(&self) -> Agent {
        (self.run, self.d.session)
    }
}

#[derive(Default)]
pub struct Report {
    modes: BTreeMap<Mode, Section>,
    files: usize,
    /// Torn lines and events from a newer client.
    unread: usize,
}

#[derive(Default)]
struct Section {
    rows: Vec<Row>,
    /// Runs whose daemon assigns a handle to each signal.
    handled: BTreeSet<Run>,
    services: Vec<Totals>,
}

#[derive(serde::Deserialize)]
struct Entry {
    started_ms: Option<u64>,
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

impl Report {
    /// Add a timeline, an export of one, or a service's totals. Pass
    /// segments of one timeline oldest first.
    pub fn add(&mut self, text: &str) {
        self.files += 1;
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            if let Ok(totals) = serde_json::from_str::<Totals>(line) {
                self.section(totals.mode).services.push(totals);
            } else if let Some(row) = row(line, self.files) {
                let section = self.section(row.d.mode);
                if row.d.correlation >= Diagnostic::HANDLES {
                    section.handled.insert(row.run);
                }
                section.rows.push(row);
            } else {
                self.unread += 1;
            }
        }
    }

    fn section(&mut self, mode: Mode) -> &mut Section {
        self.modes.entry(mode).or_default()
    }
}

fn row(line: &str, file: usize) -> Option<Row> {
    let entry: Entry = serde_json::from_str(line).ok()?;
    Some(Row {
        run: entry.started_ms.map_or((0, file), |started| (started, 0)),
        d: serde_json::from_value(entry.rest.into()).ok()?,
    })
}

/// n of d, with the share only when there is something to divide.
fn of(n: usize, d: usize) -> String {
    if d == 0 {
        return "none seen".into();
    }
    format!("{n} of {d} ({:.0}%)", 100.0 * n as f64 / d as f64)
}

/// Elapsed times, with the starts whose end was never seen beside them.
#[derive(Default)]
struct Spread {
    ms: Vec<u64>,
    open: usize,
}

impl Spread {
    fn add(&mut self, from: u64, to: Option<u64>) {
        match to {
            Some(to) => self.ms.push(to.saturating_sub(from)),
            None => self.open += 1,
        }
    }
}

impl Display for Spread {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut ms = self.ms.clone();
        ms.sort_unstable();
        if let Some(&max) = ms.last() {
            // Nearest rank: every figure is a time that was measured.
            let at = |percent: usize| seconds(ms[(ms.len() * percent).div_ceil(100) - 1]);
            write!(
                f,
                "n={} p50 {} p90 {} max {}",
                ms.len(),
                at(50),
                at(90),
                seconds(max)
            )?;
        } else {
            write!(f, "n=0")?;
        }
        write!(f, ", no end seen {}", self.open)
    }
}

fn seconds(ms: u64) -> String {
    format!("{:.3}s", ms as f64 / 1000.0)
}

/// What followed the signals sharing one correlation. Before handles, that
/// could be several signals with different advice.
#[derive(Default)]
struct Followed {
    advice: Vec<Event>,
    after: Vec<Event>,
    cleared: bool,
    resumed: bool,
}

impl Followed {
    // The tracker also links the first edit *after* a clearance back to
    // the yield. Keep it out of the evidence for work during the yield.
    fn record(&mut self, event: Event) {
        match event {
            Event::YieldCleared => self.cleared = true,
            Event::Resumed if self.cleared => self.resumed = true,
            _ if !self.cleared && OUTCOMES.contains(&event) => self.after.push(event),
            _ => {}
        }
    }

    fn saw(&self, event: Event) -> bool {
        self.after.contains(&event)
    }

    fn only(&self, advice: Event) -> bool {
        self.advice.iter().all(|&a| a == advice)
    }
}

impl Section {
    fn count(&self, event: Event) -> usize {
        self.of(event).count()
    }

    fn of(&self, event: Event) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(move |row| row.d.event == event)
    }

    /// Older daemons did not write these events. Silence is not a zero.
    fn recorded(&self, event: Event) -> String {
        let count = self.count(event);
        if self.handled.is_empty() && count == 0 {
            return "not recorded".into();
        }
        count.to_string()
    }

    /// From each start to the next end of the same agent that `ends` it.
    fn spread(&self, start: Event, end: Event, ends: impl Fn(&Row, &Row) -> bool) -> Spread {
        let mut spread = Spread::default();
        for (i, from) in self.rows.iter().enumerate() {
            if from.d.event != start {
                continue;
            }
            let to = self.rows[i..]
                .iter()
                .find(|to| to.d.event == end && to.agent() == from.agent() && ends(from, to));
            spread.add(from.d.elapsed_ms, to.map(|to| to.d.elapsed_ms));
        }
        spread
    }

    fn followed(&self) -> BTreeMap<(Agent, u64), Followed> {
        let mut signals = BTreeMap::<_, Followed>::new();
        for row in &self.rows {
            let key = (row.agent(), row.d.correlation);
            match row.d.event {
                Event::Yield | Event::Precedence | Event::Possible | Event::Cleared => {
                    signals.entry(key).or_default().advice.push(row.d.event);
                }
                event => {
                    if let Some(signal) = signals.get_mut(&key) {
                        signal.record(event);
                    }
                }
            }
        }
        signals
    }

    fn summary(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let runs: BTreeSet<_> = self.rows.iter().map(|row| row.run).collect();
        let began: BTreeSet<_> = self.of(Event::DaemonStart).map(|row| row.run).collect();
        writeln!(
            f,
            "  Client rows {}. Daemon runs {} (with extended events {}, start rotated away {}).\n  \
             Local watch starts {}, registrations ended {}.",
            self.rows.len(),
            runs.len(),
            self.handled.len(),
            runs.difference(&began).count(),
            self.count(Event::WatchStart),
            self.count(Event::End),
        )
    }

    fn sessions(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "\n  Did sessions start reporting?")?;
        // A session coming back from Away can start more than once.
        // Each run-local handle gets one attempt and at most one result.
        let mut starts = BTreeMap::new();
        let mut watched = BTreeSet::new();
        let mut complete = false;
        let last = self.rows.last().map(|row| row.run);
        for row in &self.rows {
            match row.d.event {
                Event::Start => {
                    starts
                        .entry(row.agent())
                        .or_insert((row.d.elapsed_ms, None));
                }
                Event::Changed | Event::Rescan => {
                    if let Some((_, accepted)) = starts.get_mut(&row.agent()) {
                        accepted.get_or_insert(row.d.elapsed_ms);
                    }
                }
                _ => {}
            }
            if Some(row.run) != last {
                continue;
            }
            match row.d.event {
                Event::DaemonStart | Event::IdleExit | Event::Crash => {
                    watched.clear();
                    complete = true;
                }
                Event::WatchStart => {
                    watched.insert(row.d.session);
                }
                Event::WatchStop | Event::Away | Event::End => {
                    watched.remove(&row.d.session);
                }
                _ => {}
            }
        }
        let mut times = Spread::default();
        for &(from, to) in starts.values() {
            times.add(from, to);
        }
        line(
            f,
            "first starts with a report accepted",
            of(times.ms.len(), starts.len()),
        )?;
        line(f, "time: start to first accepted report", times)?;
        let active = if complete {
            watched.len().to_string()
        } else {
            "not recorded".into()
        };
        line(f, "sessions watched at last client event", active)
    }

    fn reach(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "\n  Did a change reach a session?")?;
        let changes: BTreeMap<_, _> = self
            .rows
            .iter()
            .filter(|row| matches!(row.d.event, Event::Changed | Event::Rescan))
            .map(|row| ((row.run, row.d.position), row.d.elapsed_ms))
            .collect();
        line(f, "changes accepted", changes.len())?;
        line(
            f,
            "batches first seen by the client",
            self.count(Event::Expected),
        )?;
        let mut seen = Spread::default();
        let mut other = 0;
        for row in self.of(Event::Expected) {
            match changes.get(&(row.run, row.d.position)) {
                Some(&at) => seen.add(at, Some(row.d.elapsed_ms)),
                None => other += 1,
            }
        }
        line(f, "... with no local change at that position", other)?;
        let exact = self.spread(Event::Expected, Event::Acknowledged, |a, b| {
            a.d.position == b.d.position
        });
        let covered = self.spread(Event::Expected, Event::Acknowledged, |a, b| {
            a.d.position <= b.d.position
        });
        let total = self.count(Event::Expected);
        line(f, "printed at that position", of(exact.ms.len(), total))?;
        line(
            f,
            "... or folded into a later batch",
            covered.ms.len() - exact.ms.len(),
        )?;
        line(f, "never confirmed printed", of(covered.open, total))?;
        let offered = self.count(Event::Received) + self.count(Event::Replay);
        line(
            f,
            "output confirmed per offer",
            of(self.count(Event::Acknowledged), offered),
        )?;
        line(f, "offers repeated (retries)", self.count(Event::Replay))?;
        line(f, "offers that failed", self.recorded(Event::OutputFailed))?;
        line(
            f,
            "confirmed by a direct read",
            self.recorded(Event::ReadDirect),
        )?;
        line(f, "confirmed by a wait", self.recorded(Event::ReadWait))?;
        line(f, "reads with nothing new", self.count(Event::Silent))?;
        let queued = self.spread(Event::Queued, Event::Acknowledged, |a, b| {
            a.d.position <= b.d.position
        });
        line(f, "reminders queued", self.count(Event::Queued))?;
        line(
            f,
            "... consumed by the agent",
            self.recorded(Event::Consumed),
        )?;
        line(
            f,
            "... already outstanding (coalesced)",
            self.recorded(Event::Coalesced),
        )?;
        line(f, "... failed to queue", self.recorded(Event::QueueFailed))?;
        line(f, "... dismissed by hand", self.recorded(Event::Dismissed))?;
        line(f, "time: change to first seen", seen)?;
        line(f, "time: first seen to printed", covered)?;
        line(f, "time: reminder to printed", queued)?;
        self.failures(f)
    }

    fn failures(&self, f: &mut Formatter<'_>) -> fmt::Result {
        // A queue retry and a failed print can both concern one batch.
        // A direct read may also overtake the adapter reporting a failure.
        let mut failed = BTreeSet::new();
        let mut printed = BTreeMap::<Agent, u64>::new();
        for row in &self.rows {
            match row.d.event {
                Event::OutputFailed | Event::QueueFailed => {
                    failed.insert((row.agent(), row.d.position));
                }
                Event::Acknowledged => {
                    let cursor = printed.entry(row.agent()).or_default();
                    *cursor = (*cursor).max(row.d.position);
                }
                _ => {}
            }
        }
        let label = "batches with queue or output failures";
        if self.handled.is_empty() && failed.is_empty() {
            return line(f, label, "not recorded");
        }
        let covered = failed
            .iter()
            .filter(|(agent, position)| printed.get(agent).is_some_and(|cursor| cursor >= position))
            .count();
        line(f, label, failed.len())?;
        line(
            f,
            "... covered by confirmed output",
            of(covered, failed.len()),
        )?;
        line(
            f,
            "... still unconfirmed",
            of(failed.len() - covered, failed.len()),
        )
    }

    fn overlap(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "\n  Were overlap warnings useful?")?;
        line(f, "printed: yield", self.count(Event::Yield))?;
        line(f, "printed: precedence", self.count(Event::Precedence))?;
        line(f, "printed: possible overlap", self.count(Event::Possible))?;
        line(f, "printed: clearance", self.count(Event::Cleared))?;
        if self.handled.is_empty() {
            line(f, "recipient's own edits when printed", "not recorded")?;
        } else {
            let sides = [
                ("... committed, one known commit", Event::OwnCommitted),
                ("... dirty", Event::OwnDirty),
                ("... history names no single commit", Event::OwnUnresolved),
            ];
            let total = sides.iter().map(|&(_, side)| self.count(side)).sum();
            line(f, "recipient's own edits when printed", total)?;
            for (label, side) in sides {
                line(f, label, of(self.count(side), total))?;
            }
        }

        let signals = self.followed();
        let (clear, mixed): (Vec<_>, Vec<_>) = signals
            .iter()
            .filter(|(_, s)| s.advice.contains(&Event::Yield))
            .partition(|(_, s)| s.only(Event::Yield));
        // Every yield has exactly one first outcome, so these add up.
        let groups = clear.len() + mixed.len();
        line(f, "what followed each yield", groups)?;
        let tally = |test: &dyn Fn(&Followed) -> bool| {
            of(clear.iter().filter(|(_, s)| test(s)).count(), groups)
        };
        let (moved, edited) = (Event::Moved, Event::EditedAgain);
        line(
            f,
            "... worked elsewhere, left the lines",
            tally(&|s| s.saw(moved) && !s.saw(edited) && !s.saw(Event::Unknown)),
        )?;
        line(
            f,
            "... worked elsewhere, then edited them",
            tally(&|s| s.saw(moved) && s.saw(edited)),
        )?;
        line(
            f,
            "... edited the lines again at once",
            tally(&|s| !s.saw(moved) && s.saw(edited)),
        )?;
        line(
            f,
            "... unknown: evidence lost",
            tally(&|s| !s.saw(edited) && s.saw(Event::Unknown)),
        )?;
        line(
            f,
            "... unknown: replaced by later advice",
            tally(&|s| {
                !s.saw(moved)
                    && !s.saw(edited)
                    && !s.saw(Event::Unknown)
                    && s.saw(Event::Superseded)
            }),
        )?;
        line(
            f,
            "... unknown: nothing observed",
            tally(&|s| s.after.is_empty()),
        )?;
        // Older rows only. Their outcome may belong to the other advice.
        line(
            f,
            "... unknown: mixed with other advice",
            of(mixed.len(), groups),
        )?;

        // Only a handle ties a clearance to the yield it ended.
        let handled = clear
            .into_iter()
            .filter(|((_, correlation), _)| *correlation >= Diagnostic::HANDLES)
            .map(|(_, s)| s);
        Self::clearances(f, handled)
    }

    fn clearances<'a>(
        f: &mut Formatter<'_>,
        handled: impl Iterator<Item = &'a Followed>,
    ) -> fmt::Result {
        let (mut yields, mut cleared, mut resumed, mut moved) = (0, 0, 0, 0);
        for signal in handled {
            yields += 1;
            cleared += usize::from(signal.cleared);
            resumed += usize::from(signal.resumed);
            moved += usize::from(signal.resumed && signal.after == [Event::Moved]);
        }
        let label = "moved, cleared, then resumed per yield";
        if yields == 0 {
            line(f, label, "not recorded")?;
            return line(f, "yields later cleared", "not recorded");
        }
        line(f, label, of(moved, yields))?;
        line(f, "yields later cleared", of(cleared, yields))?;
        line(f, "... then resumed the lines", of(resumed, cleared))?;
        line(f, "... resumption not seen", of(cleared - resumed, cleared))
    }

    fn connection(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "\n  Is the service healthy? (seen by the client)")?;
        line(
            f,
            "time: disconnected to reconnected",
            self.spread(Event::Disconnected, Event::Reconnected, |_, _| true),
        )?;
        line(
            f,
            "time: observation gap to recovery",
            self.spread(Event::Gap, Event::Recovered, |_, _| true),
        )?;
        line(f, "daemon restarts", self.count(Event::Restart))?;
        if self.handled.is_empty() {
            return line(f, "lease requests", "not recorded");
        }
        let requests: BTreeSet<_> = self
            .rows
            .iter()
            .filter(|row| {
                matches!(
                    row.d.event,
                    Event::LeaseQueued | Event::LeaseGranted | Event::LeaseRefused
                )
            })
            .map(|row| (row.agent(), row.d.correlation))
            .collect();
        line(f, "lease requests", requests.len())?;
        line(
            f,
            "... granted",
            of(self.count(Event::LeaseGranted), requests.len()),
        )?;
        line(
            f,
            "... refused",
            of(self.count(Event::LeaseRefused), requests.len()),
        )?;
        line(
            f,
            "... given up while queued",
            self.count(Event::LeaseCancelled),
        )?;
        line(
            f,
            "told that a lease was lost",
            self.count(Event::LeaseLost),
        )?;
        line(
            f,
            "time: queued to granted",
            self.spread(Event::LeaseQueued, Event::LeaseGranted, |a, b| {
                a.d.correlation == b.d.correlation
            }),
        )
    }

    fn service(&self, f: &mut Formatter<'_>) -> fmt::Result {
        writeln!(f, "\n  Service totals")?;
        if self.services.is_empty() {
            return line(f, "all service counters", "not recorded");
        }
        let sum = |counter| {
            self.services
                .iter()
                .filter_map(|t| t.counters.get(&counter))
                .sum::<u64>() as usize
        };
        let share = |f: &mut Formatter<'_>, title, parts: &[(&str, Counter)]| {
            let total = parts.iter().map(|&(_, c)| sum(c)).sum();
            line(f, title, total)?;
            for &(label, counter) in parts.iter().filter(|_| total != 0) {
                line(f, label, of(sum(counter), total))?;
            }
            Ok(())
        };
        line(f, "service runs", self.services.len())?;
        share(f, "overlapping pairs, by evidence", OVERLAP_EVIDENCE)?;
        line(
            f,
            "decisions to act on, per recipient",
            sum(Counter::Decision),
        )?;
        line(f, "leases granted", sum(Counter::LeaseGranted))?;
        share(
            f,
            "leases given up or taken back",
            &[
                ("... released", Counter::LeaseReleased),
                ("... expired without renewal", Counter::LeaseExpired),
                ("... displaced at the time limit", Counter::LeaseDisplaced),
                ("... holder no longer active", Counter::LeaseInactive),
            ],
        )?;
        line(
            f,
            "stale conditional writes refused",
            sum(Counter::StaleWrite),
        )?;
        line(
            f,
            "sessions expired or revoked",
            sum(Counter::SessionExpired),
        )?;
        share(
            f,
            "webhook deliveries",
            &[
                ("... accepted", Counter::WebhookAccepted),
                ("... replayed, no effect", Counter::WebhookReplayed),
                ("... not relevant", Counter::WebhookIgnored),
                ("... rejected", Counter::WebhookRejected),
                ("... failed", Counter::WebhookFailed),
            ],
        )?;
        self.accounts(f)?;
        line(f, "dashboard streams opened", sum(Counter::DashboardOpened))?;
        line(f, "... ended by the service", sum(Counter::DashboardLost))?;
        share(
            f,
            "dashboard refreshes due",
            &[
                ("... sent", Counter::DashboardRefreshed),
                ("... folded into a pending one", Counter::DashboardCoalesced),
            ],
        )?;
        share(
            f,
            "session requests",
            &[
                ("... served", Counter::RequestOk),
                ("... refused (4xx)", Counter::RequestRejected),
                ("... failed (5xx)", Counter::RequestFailed),
            ],
        )?;
        for (label, timing) in [
            ("handling: session request", Timing::Request),
            ("handling: webhook", Timing::Webhook),
            ("handling: dashboard view", Timing::DashboardView),
        ] {
            line(f, label, self.handling(timing))?;
        }
        Ok(())
    }

    fn accounts(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for &(label, counter) in ACCOUNT_COUNTERS {
            let values = self
                .services
                .iter()
                .filter_map(|t| t.counters.get(&counter));
            let (total, runs) = values.fold((0, 0), |(sum, runs), n| (sum + n, runs + 1));
            let all = self.services.len();
            match runs {
                0 => line(f, label, "not recorded")?,
                n if n == all => line(f, label, total)?,
                _ => line(f, label, format!("{total} ({runs} of {all} runs recorded)"))?,
            }
        }
        let active = self
            .services
            .iter()
            .max_by_key(|t| (t.started_ms, t.elapsed_ms))
            .and_then(|t| t.counters.get(&Counter::ConnectedSessions))
            .map_or_else(|| "not recorded".into(), u64::to_string);
        line(f, "connected sessions at latest snapshot", active)
    }

    /// Buckets give only a bound: "<=50ms" is the edge the rank falls under.
    fn handling(&self, timing: Timing) -> String {
        let mut slots = [0; BUCKETS.len() + 1];
        for totals in &self.services {
            for (slot, n) in slots
                .iter_mut()
                .zip(totals.timings.get(&timing).into_iter().flatten())
            {
                *slot += n;
            }
        }
        let n: u64 = slots.iter().sum();
        if n == 0 {
            return "n=0".into();
        }
        let at = |percent: u64| {
            let rank = (n * percent).div_ceil(100);
            let mut seen = 0;
            let slot = slots.iter().position(|count| {
                seen += count;
                seen >= rank
            });
            match slot.and_then(|slot| BUCKETS.get(slot)) {
                Some(bound) => format!("<={bound}ms"),
                None => format!(">{}ms", BUCKETS[BUCKETS.len() - 1]),
            }
        };
        format!("n={n} p50 {} p90 {} max {}", at(50), at(90), at(100))
    }
}

const ACCOUNT_COUNTERS: &[(&str, Counter)] = &[
    ("successful sign-ins", Counter::SignedIn),
    ("pairing codes issued", Counter::PairStarted),
    ("pairing codes approved", Counter::PairApproved),
    ("device grants issued", Counter::PairGranted),
    (
        "paired sessions first connected",
        Counter::PairedSessionConnected,
    ),
    ("device grants revoked", Counter::DeviceRevoked),
    ("personal workspaces deleted", Counter::WorkspaceDeleted),
    ("account requests refused (4xx)", Counter::AccountRejected),
    ("account requests failed (5xx)", Counter::AccountFailed),
];

fn line(f: &mut Formatter<'_>, label: &str, value: impl Display) -> fmt::Result {
    writeln!(f, "    {label:<43}{value}")
}

impl Display for Report {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.modes.is_empty() {
            writeln!(f, "No diagnostics recorded.")?;
        }
        for (mode, section) in self.modes.iter().rev() {
            let title = match mode {
                Mode::SubstateOnly => "Development, Substate only",
                Mode::ZircAssisted => "Development, with Zirc",
                Mode::Hosted => "Hosted service",
                Mode::HostedSmoke => "Hosted smoke tests, not real use",
                Mode::Fixture => "Fixtures and automated checks, not real use",
            };
            writeln!(f, "{title}")?;
            if section.rows.is_empty() {
                writeln!(f, "  No client rows.")?;
            } else {
                section.summary(f)?;
                section.sessions(f)?;
                section.reach(f)?;
                section.overlap(f)?;
                section.connection(f)?;
            }
            section.service(f)?;
            writeln!(f)?;
        }
        if self.unread != 0 {
            writeln!(
                f,
                "{} lines could not be read and are not counted.",
                self.unread
            )?;
        }
        write!(
            f,
            "Printed means the CLI wrote it. Only a later observed edit shows what a\n\
             session did, and that edit may have had another cause. No count here says\n\
             that a warning was right, or that a conflict was avoided.\n"
        )
    }
}
