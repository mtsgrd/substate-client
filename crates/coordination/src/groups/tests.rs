use super::*;
use State::{Running, Uncertain, Waiting};

fn runner() -> MachineId {
    MachineId("runner".into())
}

fn create(name: &str, limit: u32) -> Request {
    Request::Create {
        name: name.into(),
        limit,
        detail: Some("Staging".into()),
    }
}

fn job(n: usize) -> String {
    format!("{n:032x}")
}

fn run(n: usize) -> Request {
    Request::Run {
        name: "deploy".into(),
        job: job(n),
    }
}

fn finish(n: usize) -> Request {
    Request::Finish {
        name: "deploy".into(),
        job: job(n),
    }
}

fn resolve(n: usize) -> Request {
    Request::Resolve {
        name: "deploy".into(),
        job: job(n),
    }
}

fn queue(limit: u32, jobs: usize) -> Workspace {
    let mut w = Workspace::default();
    w.apply(&runner(), &create("deploy", limit)).unwrap();
    for i in 1..=jobs {
        w.apply(&runner(), &run(i)).unwrap();
    }
    w
}

fn check(w: &Workspace, expected: &[(usize, State)]) {
    let entries: Vec<_> = expected
        .iter()
        .map(|&(n, state)| Job { id: job(n), state })
        .collect();
    assert_eq!(w.list()[0].jobs, entries);
}

#[test]
fn jobs_share_a_limit_even_on_one_machine_and_wake_in_order() {
    let mut w = queue(2, 5);
    w.apply(&runner(), &finish(2)).unwrap();
    check(
        &w,
        &[(1, Running), (3, Running), (4, Waiting), (5, Waiting)],
    );
    let wire = serde_json::to_string(&w.list()).unwrap();
    assert!(!wire.contains("runner"));
    assert_eq!(w.apply(&runner(), &run(3)), Err("duplicate job"));
    assert_eq!(w.apply(&runner(), &finish(4)), Err("job not running"));
    assert!(w.apply(&runner(), &resolve(1)).is_err());
    assert_eq!(serde_json::to_string(&w.list()).unwrap(), wire);
    w.disconnect(&runner(), "deploy", &job(4), Delivery::Possible)
        .unwrap();
    w.apply(&runner(), &finish(1)).unwrap();
    check(&w, &[(3, Running), (5, Running)]);
}

#[test]
fn uncertainty_holds_capacity_until_verified_stop_or_runner_finish() {
    let mut w = queue(1, 3);
    let other = MachineId("other".into());
    let close = |w: &mut Workspace, machine: &MachineId, n| {
        w.disconnect(machine, "deploy", &job(n), Delivery::Possible)
    };
    assert_eq!(close(&mut w, &other, 1), Err(DENIED));
    assert_eq!(close(&mut w, &runner(), 1), Ok(true));
    assert_eq!(close(&mut w, &runner(), 1), Ok(false));
    assert_eq!(w.apply(&other, &finish(1)), Err(DENIED));
    check(&w, &[(1, Uncertain), (2, Waiting), (3, Waiting)]);
    w.apply(&runner(), &finish(1)).unwrap();
    assert_eq!(close(&mut w, &runner(), 1), Ok(false));
    assert_eq!(close(&mut w, &runner(), 2), Ok(true));
    w.apply(&other, &resolve(2)).unwrap();
    check(&w, &[(3, Running)]);
}

#[test]
fn only_a_known_unsent_grant_can_be_cancelled_after_promotion() {
    let mut w = queue(1, 3);
    w.apply(&runner(), &finish(1)).unwrap();
    w.disconnect(&runner(), "deploy", &job(2), Delivery::Unsent)
        .unwrap();
    check(&w, &[(3, Running)]);
    w.disconnect(&runner(), "deploy", &job(3), Delivery::Possible)
        .unwrap();
    w.disconnect(&runner(), "deploy", &job(3), Delivery::Unsent)
        .unwrap();
    check(&w, &[(3, Uncertain)]);
}

#[test]
fn restart_drops_waiters_and_never_grants_a_slot_by_timeout() {
    let mut w = queue(2, 4);
    w.disconnect(&runner(), "deploy", &job(1), Delivery::Possible)
        .unwrap();
    let mut restored: Workspace = serde_json::from_slice(&serde_json::to_vec(&w).unwrap()).unwrap();
    assert!(restored.needs_recovery());
    restored.recover();
    assert!(!restored.needs_recovery());
    restored.recover();
    restored.apply(&runner(), &run(5)).unwrap();
    check(&restored, &[(1, Uncertain), (2, Uncertain), (5, Waiting)]);
    restored.apply(&runner(), &finish(2)).unwrap();
    check(&restored, &[(1, Uncertain), (5, Running)]);
}

#[test]
fn names_and_capacity_are_explicit_and_independent() {
    let mut w = Workspace::default();
    assert_eq!(w.apply(&runner(), &run(1)), Err(UNKNOWN_GROUP));
    assert!(w.apply(&runner(), &create("deploy", 0)).is_err());
    assert!(w.list().is_empty());
    w.apply(&runner(), &create("deploy", 1)).unwrap();
    w.apply(&runner(), &create("test", 2)).unwrap();
    assert!(w.apply(&runner(), &create("deploy", 2)).is_err());
    w.apply(&runner(), &run(1)).unwrap();
    let test = |n| Request::Run {
        name: "test".into(),
        job: job(n),
    };
    assert_eq!(w.apply(&runner(), &test(1)), Err("duplicate job"));
    w.apply(&runner(), &test(2)).unwrap();
    assert_eq!(w.list()[1].jobs[0].state, Running);
    assert_eq!(w.list()[0].limit, 1);
}

#[test]
fn capacity_bounds_fail_closed_and_free_up_after_completion() {
    let mut w = queue(1, MAX_JOBS);
    for i in 1..MAX_GROUPS {
        w.apply(&runner(), &create(&format!("test{i}"), 1)).unwrap();
    }
    assert!(w.apply(&runner(), &create("another", 1)).is_err());
    assert_eq!(w.apply(&runner(), &run(0)), Err("group full"));
    w.apply(&runner(), &finish(1)).unwrap();
    w.apply(&runner(), &run(0)).unwrap();
    assert_eq!(w.list()[0].jobs.len(), MAX_JOBS);
}
