//! The scenario the overlap tests play: sessions reporting work, and what
//! each is told.
use crate::{Coordinator, Tally};
use std::ops::RangeInclusive;
use substate_protocol::{
    Advice, Lines, ReportId, SessionId, Signal, WorkingSet, delivery::coalesce,
};
use substate_testkit::{FILE, Spans, Work, id, lines, work};

/// Who is told what about the team's file, and where: `None` is the whole of it.
pub type Event = (String, Advice, Option<Lines>);

pub fn on(name: &str, advice: Advice, range: RangeInclusive<u32>) -> Event {
    (name.into(), advice, Some(lines(range)))
}

pub fn whole(name: &str, advice: Advice) -> Event {
    (name.into(), advice, None)
}

/// Sessions in the order the service hears of them. Each step gives the team
/// after it, so a scenario reads as one chain.
#[derive(Clone)]
pub struct Team {
    coordinator: Coordinator,
    file: &'static str,
    position: u64,
    /// Everything told so far, which the last step's begins at `before`.
    inbox: Vec<(SessionId, Signal)>,
    before: usize,
}

pub fn team() -> Team {
    team_on(FILE)
}

/// A team whose one file is this, in a repository that generates `generated/api.rs`.
pub fn team_on(file: &'static str) -> Team {
    Team {
        coordinator: Coordinator::with_generated_paths(["generated/api.rs"]),
        file,
        position: 0,
        inbox: Vec::new(),
        before: 0,
    }
}

impl Team {
    pub fn reports(mut self, name: &str, work: WorkingSet) -> Self {
        self.position += 1;
        let report = ReportId(self.position.to_string());
        let work = WorkingSet { report, ..work };
        work.validate().unwrap();
        let told = self.coordinator.apply(&id(name), self.position, work);
        self.delivered(told)
    }

    /// It edits these lines of the file alone, on a branch not pushed yet.
    pub fn edits(self, name: &str, spans: impl Spans) -> Self {
        let work = work().and(self.file, spans);
        self.reports(name, work)
    }

    /// Its pushed branch changes these lines of the file alone.
    pub fn pushes(self, name: &str, spans: impl Spans) -> Self {
        let work = work().and(self.file, spans);
        self.reports(
            name,
            WorkingSet {
                pushed: true,
                ..work
            },
        )
    }

    /// Its pushed branch changes these lines in this very commit, which
    /// others that hold it hold too.
    pub fn commits(self, name: &str, digit: char, spans: impl Spans) -> Self {
        let work = work().and(self.file, spans).committed(digit);
        self.reports(
            name,
            WorkingSet {
                pushed: true,
                ..work
            },
        )
    }

    /// Its work is in, so it changes no file any more.
    pub fn lands(self, name: &str) -> Self {
        self.reports(name, work())
    }

    /// It ends, or is given up as gone.
    pub fn leaves(mut self, name: &str) -> Self {
        self.position += 1;
        let report = ReportId(self.position.to_string());
        let told = self.coordinator.expire(&id(name), self.position, report);
        self.delivered(told)
    }

    /// Every step meets a coordinator just loaded, as after a restart.
    fn delivered(mut self, told: Vec<(SessionId, Signal)>) -> Self {
        self.before = self.inbox.len();
        self.inbox.extend(told);
        let loaded = Coordinator::restore(&self.coordinator.saved().unwrap()).unwrap();
        let live = std::mem::replace(&mut self.coordinator, loaded);
        self.coordinator.generated = live.generated;
        self.coordinator.tally = live.tally;
        self
    }

    /// What the last step told everyone, in the order it did.
    pub fn told(&self) -> Vec<Event> {
        let from = (self.position, self.position.to_string());
        let told = self.inbox[self.before..].iter().map(|(to, signal)| {
            assert_eq!((signal.position, &signal.report.0), (from.0, &from.1));
            self.event(&to.0, signal)
        });
        told.collect()
    }

    /// What the last step told one session, whole.
    pub fn heard(&self, name: &str) -> Vec<Signal> {
        let told = self.inbox[self.before..].iter();
        let told = told.filter(|(to, _)| to.0 == name);
        told.map(|(_, signal)| signal.clone()).collect()
    }

    /// The one thing the last step told a session.
    pub fn heard_one(&self, name: &str) -> Signal {
        let mut heard = self.heard(name);
        assert_eq!(heard.len(), 1, "{heard:?}");
        heard.remove(0)
    }

    /// What a session that never read its inbox finds there, coalesced as
    /// the server does.
    pub fn unread(&self, name: &str) -> Vec<(u64, Advice, Option<Lines>)> {
        let unread = self.inbox.iter().filter(|(to, _)| to.0 == name);
        let unread = coalesce(unread.map(|(_, signal)| signal.clone()).collect());
        let unread = unread.into_iter();
        unread.map(|s| (s.position, s.advice, s.lines)).collect()
    }

    /// The advice that stands for a session, as when it asks again.
    pub fn sees(&self, name: &str) -> Vec<Event> {
        let current = self.standing(name).into_iter();
        current.map(|signal| self.event(name, &signal)).collect()
    }

    pub fn standing(&self, name: &str) -> Vec<Signal> {
        self.coordinator.current(&id(name))
    }

    /// Why the last step's pairs did or did not meet.
    pub fn tally(mut self) -> Tally {
        self.coordinator.take_tally()
    }

    /// Counts from here on.
    pub fn uncounted(mut self) -> Self {
        self.coordinator.take_tally();
        self
    }

    fn event(&self, to: &str, signal: &Signal) -> Event {
        assert_eq!(signal.path, self.file, "ask `heard` where paths matter");
        (to.into(), signal.advice, signal.lines)
    }
}
