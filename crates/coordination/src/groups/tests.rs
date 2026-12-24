use super::*;
use State::{Running, Uncertain, Waiting};

fn runner() -> MachineId {
    MachineId("runner".into())
}

fn job(n: usize) -> String {
    format!("{n:032x}")
}

fn run_in(name: &str, limit: u32, n: usize) -> Request {
    Request::Run {
        name: name.into(),
        limit,
        job: job(n),
        session: None,
    }
}

fn finish(n: usize) -> Request {
    Request::Finish {
        name: "deploy".into(),
        job: job(n),
    }
}

fn clear(n: usize) -> Request {
    Request::Clear {
        name: "deploy".into(),
        job: job(n),
    }
}

fn queue(limit: u32, jobs: usize) -> Workspace {
    let mut w = Workspace::default();
    for i in 1..=jobs {
        w.apply(&runner(), &run_in("deploy", limit, i)).unwrap();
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
    assert_eq!(
        w.apply(&runner(), &run_in("deploy", 2, 3)),
        Err("duplicate job")
    );
    assert_eq!(w.apply(&runner(), &finish(4)), Err("job not running"));
    assert!(w.apply(&runner(), &clear(1)).is_err());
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
    assert_eq!(w.runner("deploy", &job(1)), Some(&runner()));
    w.apply(&runner(), &finish(1)).unwrap();
    assert_eq!(close(&mut w, &runner(), 1), Ok(false));
    assert_eq!(close(&mut w, &runner(), 2), Ok(true));
    w.apply(&other, &clear(2)).unwrap();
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
    restored.apply(&runner(), &run_in("deploy", 2, 5)).unwrap();
    check(&restored, &[(1, Uncertain), (2, Uncertain), (5, Waiting)]);
    restored.apply(&runner(), &finish(2)).unwrap();
    check(&restored, &[(1, Uncertain), (5, Running)]);
}

#[test]
fn the_first_run_creates_a_queue_and_the_last_job_ends_it() {
    let mut w = Workspace::default();
    assert!(w.apply(&runner(), &run_in("deploy", 0, 1)).is_err());
    assert!(w.is_empty());
    w.apply(&runner(), &run_in("deploy", 1, 1)).unwrap();
    w.apply(&runner(), &run_in("test", 2, 2)).unwrap();
    assert_eq!(
        w.apply(&runner(), &run_in("test", 2, 1)),
        Err("duplicate job")
    );
    assert_eq!(w.list()[1].jobs[0].state, Running);
    assert_eq!(
        w.keys()["deploy"].value,
        serde_json::json!({"limit":1,"running":[job(1)],"waiting":[],"uncertain":[]})
    );
    w.apply(&runner(), &finish(1)).unwrap();
    assert_eq!(w.keys().keys().collect::<Vec<_>>(), ["test"]);
    assert_eq!(w.apply(&runner(), &finish(1)), Err(UNKNOWN_GROUP));
    w.disconnect(&runner(), "test", &job(2), Delivery::Unsent)
        .unwrap();
    assert!(w.is_empty());
}

#[test]
fn a_new_limit_replaces_the_old_and_running_jobs_keep_their_slots() {
    let mut w = queue(1, 3);
    w.apply(&runner(), &run_in("deploy", 3, 4)).unwrap();
    check(
        &w,
        &[(1, Running), (2, Running), (3, Running), (4, Waiting)],
    );
    w.apply(&runner(), &run_in("deploy", 1, 5)).unwrap();
    w.apply(&runner(), &finish(1)).unwrap();
    check(
        &w,
        &[(2, Running), (3, Running), (4, Waiting), (5, Waiting)],
    );
    assert_eq!(w.list()[0].limit, 1);
}

#[test]
fn capacity_bounds_fail_closed_and_free_up_after_completion() {
    let mut w = queue(1, MAX_JOBS - MAX_GROUPS + 1);
    for i in 1..MAX_GROUPS {
        w.apply(&runner(), &run_in(&format!("test{i}"), 1, MAX_JOBS + i))
            .unwrap();
    }
    assert_eq!(
        w.apply(&runner(), &run_in("another", 1, 0)),
        Err("queue full")
    );
    w.apply(&runner(), &finish(1)).unwrap();
    assert_eq!(
        w.apply(&runner(), &run_in("another", 1, 0)),
        Err("too many queues")
    );
    w.apply(&runner(), &run_in("deploy", 1, 0)).unwrap();
    assert_eq!(w.list()[0].jobs.len(), MAX_JOBS - MAX_GROUPS + 1);
}

#[test]
fn a_job_is_dated_by_when_it_started_waiting_then_running() {
    let mut w = queue(1, 2);
    let since = |w: &Workspace| {
        w.entries("deploy")
            .iter()
            .map(|e| e.since)
            .collect::<Vec<_>>()
    };
    w.stamp(10);
    w.stamp(20);
    assert_eq!(since(&w), [Some(10), Some(10)]);
    w.apply(&runner(), &finish(1)).unwrap();
    w.stamp(30);
    assert_eq!(since(&w), [Some(30)]);
    // Nobody saw it stop, so it is still as old as its start.
    w.disconnect(&runner(), "deploy", &job(2), Delivery::Possible)
        .unwrap();
    w.stamp(40);
    assert_eq!(since(&w), [Some(30)]);
    assert!(w.entries("other").is_empty());
}
