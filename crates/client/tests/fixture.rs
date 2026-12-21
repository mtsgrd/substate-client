use substate_client::fixture::{FakeService, Scenario, Step};
use substate_protocol::{Service, SessionId};

#[test]
fn retrying_a_scripted_wake_after_recovery_preserves_its_position() {
    let scenario = Scenario::login();
    let (
        index,
        Step {
            session,
            work,
            expected,
        },
    ) = scenario
        .steps
        .iter()
        .enumerate()
        .find(|(_, step)| !step.expected.is_empty())
        .unwrap();
    let mut service = FakeService::recover(&scenario, index + 1).unwrap();
    let actor = scenario.actor(session).unwrap();
    let position = service.report(&actor, work.clone()).unwrap();
    assert_eq!(position, index as u64 + 1);
    for (id, advice) in expected {
        let recipient = scenario.actor(id).unwrap();
        let wake = service.wait(&recipient, position - 1).unwrap().unwrap();
        let signals: Vec<_> = wake.signals().collect();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].advice, *advice);
        assert!(service.wait(&recipient, position).unwrap().is_none());
    }
    assert!(scenario.actor(&SessionId("unknown".into())).is_err());
}
