use substate_client::fixture::{FakeService, Scenario, Step};
use substate_protocol::{Service, SessionId};

/// The first step that wakes a session, reported again after a recovery:
/// its place in the script, the service and the position it was given.
fn retried(scenario: &Scenario) -> (usize, &Step, FakeService<'_>, u64) {
    let mut steps = scenario.steps.iter().enumerate();
    let (index, step) = steps.find(|(_, step)| !step.expected.is_empty()).unwrap();
    let mut service = FakeService::recover(scenario, index + 1).unwrap();
    let actor = scenario.actor(&step.session).unwrap();
    let position = service.report(&actor, step.work.clone()).unwrap();
    (index, step, service, position)
}

#[test]
fn a_step_retried_after_recovery_keeps_its_position() {
    let scenario = Scenario::login();
    let (index, _, _, position) = retried(&scenario);
    assert_eq!(position, index as u64 + 1);
}

#[test]
fn a_wake_retried_after_recovery_is_heard_once() {
    let scenario = Scenario::login();
    let (_, step, service, position) = retried(&scenario);
    for (id, advice) in &step.expected {
        let recipient = scenario.actor(id).unwrap();
        let wake = service.wait(&recipient, position - 1).unwrap().unwrap();
        let heard: Vec<_> = wake.signals().map(|signal| signal.advice).collect();
        assert_eq!(heard, [*advice]);
        assert!(service.wait(&recipient, position).unwrap().is_none());
    }
}

#[test]
fn a_scenario_knows_only_its_own_sessions() {
    let unknown = SessionId("unknown".into());
    assert!(Scenario::login().actor(&unknown).is_err());
}
