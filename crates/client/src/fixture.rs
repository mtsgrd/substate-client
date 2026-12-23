//! A scripted service for the shared login scenario. The fixture supplies
//! recipients and advice. The client never decides who overlaps or goes first.
use serde::Deserialize;
use std::collections::BTreeMap;
use substate_observation::{Observer, Snapshots};
use substate_protocol::{
    Advice, Audience, Batch, MachineId, Registration, Scope, Service, SessionId, Signal, WorkingSet,
};

#[derive(Deserialize)]
pub struct Scenario {
    pub scope: Scope,
    pub sessions: Vec<SessionId>,
    pub steps: Vec<Step>,
}

#[derive(Deserialize)]
pub struct Step {
    pub session: SessionId,
    pub work: WorkingSet,
    #[serde(default)]
    pub expected: BTreeMap<SessionId, Advice>,
}

impl Scenario {
    pub fn login() -> Self {
        serde_json::from_str(include_str!("../../../tests/fixtures/login.json"))
            .expect("valid login fixture")
    }

    pub fn actor(&self, id: &SessionId) -> Result<Registration, &'static str> {
        if !self.sessions.contains(id) {
            return Err("unknown fixture session");
        }
        let Audience::Personal(person) = &self.scope.audience else {
            return Err("expected personal fixture scope");
        };
        Ok(Registration {
            scope: self.scope.clone(),
            person: person.clone(),
            machine: MachineId("local".into()),
            session: id.clone(),
        })
    }

    pub fn next_actor(&self, step: usize) -> Result<Registration, &'static str> {
        self.actor(&self.steps.get(step).ok_or("fixture complete")?.session)
    }

    pub fn observe(&self, service: &mut impl Service, step: usize) -> Result<u64, &'static str> {
        let actor = self.next_actor(step)?;
        let mut source = Snapshots(vec![self.steps[step].work.clone()].into_iter());
        let work = source.next_snapshot()?.ok_or("missing fixture snapshot")?;
        service.report(&actor, work)
    }
}

pub struct FakeService<'a> {
    scenario: &'a Scenario,
    accepted: usize,
    inbox: BTreeMap<SessionId, Vec<Signal>>,
}

impl<'a> FakeService<'a> {
    /// Rebuild the fake remote stream from the first `steps` reports. No file
    /// contents, paths or wake bodies need to go into the local checkpoint.
    pub fn recover(scenario: &'a Scenario, steps: usize) -> Result<Self, &'static str> {
        let mut service = Self {
            scenario,
            accepted: 0,
            inbox: BTreeMap::new(),
        };
        for step in 0..steps {
            scenario.observe(&mut service, step)?;
        }
        Ok(service)
    }
}

impl Service for FakeService<'_> {
    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str> {
        let index = self
            .scenario
            .steps
            .iter()
            .position(|step| step.session == actor.session && step.work.report == work.report)
            .ok_or("unknown fixture report")?;
        let step = &self.scenario.steps[index];
        if index > self.accepted
            || self.scenario.actor(&step.session)? != *actor
            || step.work != work
        {
            return Err("unexpected fixture report");
        }
        let position = index as u64 + 1;
        if index == self.accepted {
            for (id, &advice) in &step.expected {
                // In login.json each wake concerns a single file. A clear
                // refers to the same file as the recipient's previous wake.
                let inbox = self.inbox.entry(id.clone()).or_default();
                let (path, lines) = match work.files.first_key_value() {
                    Some((path, ranges)) => (
                        path.clone(),
                        ranges.as_ref().and_then(|r| r.first().copied()),
                    ),
                    None => {
                        let previous = inbox.last().ok_or("missing fixture wake")?;
                        (previous.path.clone(), previous.lines)
                    }
                };
                inbox.push(Signal {
                    position,
                    report: work.report.clone(),
                    advice,
                    path,
                    lines,
                    other: None,
                    branch: None,
                    repeat: false,
                    rebase: false,
                    // Every branch in login.json is pushed, so a yield says so.
                    pushed: advice == Advice::Yield,
                    waiting: false,
                    build_on: None,
                });
            }
            self.accepted += 1;
        }
        Ok(position)
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        if self.scenario.actor(&actor.session)? != *actor {
            return Err("unexpected fixture actor");
        }
        let signals: Vec<_> = self
            .inbox
            .get(&actor.session)
            .into_iter()
            .flatten()
            .filter(|s| s.position > after)
            .cloned()
            .collect();
        let signals = substate_protocol::delivery::coalesce(signals);
        // The scripted advice arrives as the service sends it: in the
        // session's advice and notes keys.
        let told = signals.into_iter().map(substate_protocol::Told::Advice);
        let batch = Batch::told(&actor.session.0, self.accepted as u64, told.collect());
        Ok(batch.wakes().then_some(batch))
    }
}
