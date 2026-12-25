//! Who runs and who waits as jobs of one queue come and go.
use super::*;
use Delivery::{Possible, Unsent};
use State::{Running, Uncertain, Waiting};
use substate_testkit::queues::{DEPLOY, clear, finish, job, number, run};

fn machine(name: &str) -> MachineId {
    MachineId(name.into())
}

/// Queues whose jobs all run on one machine, `runner`. Each step gives the
/// queues after it.
#[derive(Default)]
struct Queues(Workspace);

/// Jobs from 1 on, of the queue `deploy`.
fn queue(limit: u32, jobs: usize) -> Queues {
    (1..=jobs).fold(Queues::default(), |queues, n| {
        queues.takes(&run(DEPLOY, limit, n))
    })
}

impl Queues {
    fn takes(mut self, request: &Request) -> Self {
        self.0.apply(&machine("runner"), request).unwrap();
        self
    }

    fn finishes(self, n: usize) -> Self {
        self.takes(&finish(n))
    }

    /// Why a machine's request is refused, which must change nothing.
    fn refuses(&mut self, from: &str, request: &Request) -> &'static str {
        let before = serde_json::to_string(&self.0).unwrap();
        let reason = self.0.apply(&machine(from), request).unwrap_err();
        assert_eq!(serde_json::to_string(&self.0).unwrap(), before);
        reason
    }

    /// Whether the machine losing contact changes the job.
    fn lost(&mut self, from: &str, n: usize, grant: Delivery) -> Result<bool, &'static str> {
        self.0.disconnect(&machine(from), DEPLOY, &job(n), grant)
    }

    fn loses(mut self, n: usize, grant: Delivery) -> Self {
        self.lost("runner", n, grant).unwrap();
        self
    }

    /// Saved and read back, as by a server that starts again.
    fn restarted(self) -> Self {
        let saved = serde_json::to_vec(&self.0).unwrap();
        let mut queues: Workspace = serde_json::from_slice(&saved).unwrap();
        assert!(queues.needs_recovery());
        queues.recover();
        assert!(!queues.needs_recovery());
        Self(queues)
    }

    fn jobs(&self) -> Vec<(usize, State)> {
        let jobs = self.0.list().remove(0).jobs.into_iter();
        jobs.map(|j| (number(&j.id), j.state)).collect()
    }
}

#[test]
fn jobs_share_a_limit_even_on_one_machine_and_run_in_order() {
    let queue = queue(2, 5).finishes(2);
    let jobs = [(1, Running), (3, Running), (4, Waiting), (5, Waiting)];
    assert_eq!(queue.jobs(), jobs);
}

#[test]
fn a_waiter_that_leaves_loses_its_turn() {
    let queue = queue(2, 5).finishes(2).loses(4, Possible).finishes(1);
    assert_eq!(queue.jobs(), [(3, Running), (5, Running)]);
}

#[test]
fn the_list_never_names_the_machine() {
    let list = serde_json::to_string(&queue(2, 5).0.list()).unwrap();
    assert!(!list.contains("runner"), "{list}");
}

#[test]
fn a_request_for_a_job_in_another_state_is_refused() {
    assert_eq!(
        queue(2, 3).refuses("runner", &run(DEPLOY, 2, 3)),
        "duplicate job"
    );
    assert_eq!(queue(2, 3).refuses("runner", &finish(3)), "job not running");
    // A running job is cleared by no one.
    queue(2, 3).refuses("runner", &clear(1));
}

#[test]
fn only_a_jobs_own_machine_speaks_for_it() {
    assert_eq!(queue(1, 3).lost("other", 1, Possible), Err(DENIED));
    assert_eq!(
        queue(1, 3).loses(1, Possible).refuses("other", &finish(1)),
        DENIED
    );
}

#[test]
fn a_job_that_lost_contact_holds_its_slot() {
    let queue = queue(1, 3).loses(1, Possible);
    assert_eq!(queue.jobs(), [(1, Uncertain), (2, Waiting), (3, Waiting)]);
    assert_eq!(queue.0.runner(DEPLOY, &job(1)), Some(&machine("runner")));
}

#[test]
fn losing_contact_changes_a_job_once() {
    let mut queue = queue(1, 3);
    let twice = [1, 1].map(|n| queue.lost("runner", n, Possible));
    assert_eq!(twice, [Ok(true), Ok(false)]);
    assert_eq!(queue.finishes(1).lost("runner", 1, Possible), Ok(false));
}

#[test]
fn an_uncertain_job_ends_as_its_runner_finishes_it_or_anyone_clears_it() {
    for end in [finish(1), clear(1)] {
        let from = machine(if matches!(end, Request::Clear { .. }) {
            "other"
        } else {
            "runner"
        });
        let mut queue = queue(1, 2).loses(1, Possible);
        queue.0.apply(&from, &end).unwrap();
        assert_eq!(queue.jobs(), [(2, Running)]);
    }
}

#[test]
fn only_a_grant_known_to_be_unsent_is_cancelled() {
    for (grant, jobs) in [
        (Unsent, vec![(3, Running)]),
        (Possible, vec![(2, Uncertain), (3, Waiting)]),
    ] {
        let promoted = queue(1, 3).finishes(1);
        assert_eq!(promoted.loses(2, grant).jobs(), jobs);
    }
}

#[test]
fn an_uncertain_job_stays_so_whatever_is_said_of_its_grant() {
    let queue = queue(1, 1).loses(1, Possible).loses(1, Unsent);
    assert_eq!(queue.jobs(), [(1, Uncertain)]);
}

/// Two were running and two waited as the server stopped.
fn restarted() -> Queues {
    let restarted = queue(2, 4).loses(1, Possible).restarted();
    restarted.takes(&run(DEPLOY, 2, 5))
}

#[test]
fn a_restart_drops_waiters_and_never_grants_a_slot_by_timeout() {
    assert_eq!(
        restarted().jobs(),
        [(1, Uncertain), (2, Uncertain), (5, Waiting)]
    );
}

#[test]
fn a_job_that_finishes_after_a_restart_frees_its_slot() {
    assert_eq!(
        restarted().finishes(2).jobs(),
        [(1, Uncertain), (5, Running)]
    );
}

#[test]
fn a_run_with_no_limit_is_refused_and_creates_no_queue() {
    let mut none = Queues::default();
    none.refuses("runner", &run(DEPLOY, 0, 1));
    assert!(none.0.is_empty());
}

fn two_queues() -> Queues {
    queue(1, 1).takes(&run("test", 2, 2))
}

#[test]
fn the_first_run_creates_a_queue_with_a_key_of_its_own() {
    let key = serde_json::json!({"limit": 1, "running": [job(1)], "waiting": [], "uncertain": []});
    assert_eq!(two_queues().0.keys()[DEPLOY].value, key);
    assert_eq!(two_queues().0.list()[1].jobs[0].state, Running);
}

#[test]
fn a_job_is_in_one_queue_only() {
    let reason = two_queues().refuses("runner", &run("test", 2, 1));
    assert_eq!(reason, "duplicate job");
}

#[test]
fn the_last_job_ends_its_queue() {
    let mut left = two_queues().finishes(1);
    assert!(left.0.keys().into_keys().eq(["test"]));
    assert_eq!(left.refuses("runner", &finish(1)), UNKNOWN_GROUP);
    assert!(queue(1, 1).loses(1, Unsent).0.is_empty());
}

#[test]
fn a_higher_limit_starts_waiting_jobs() {
    let raised = queue(1, 3).takes(&run(DEPLOY, 3, 4));
    let jobs = [(1, Running), (2, Running), (3, Running), (4, Waiting)];
    assert_eq!(raised.jobs(), jobs);
}

#[test]
fn a_lower_limit_leaves_running_jobs_their_slots() {
    let lowered = queue(3, 4).takes(&run(DEPLOY, 1, 5)).finishes(1);
    let jobs = [(2, Running), (3, Running), (4, Waiting), (5, Waiting)];
    assert_eq!(
        (lowered.jobs(), lowered.0.list()[0].limit),
        (jobs.into(), 1)
    );
}

/// As many jobs as fit, in as many queues.
fn full() -> Queues {
    let most = queue(1, MAX_JOBS - MAX_GROUPS + 1);
    (1..MAX_GROUPS).fold(most, |full, n| {
        full.takes(&run(&format!("test{n}"), 1, MAX_JOBS + n))
    })
}

#[test]
fn a_store_full_of_jobs_or_of_queues_takes_no_more() {
    let another = run("another", 1, 0);
    assert_eq!(full().refuses("runner", &another), "queue full");
    assert_eq!(
        full().finishes(1).refuses("runner", &another),
        "too many queues"
    );
}

#[test]
fn a_job_that_ends_makes_room_for_one() {
    let refilled = full().finishes(1).takes(&run(DEPLOY, 1, 0));
    assert_eq!(refilled.jobs().len(), MAX_JOBS - MAX_GROUPS + 1);
}

impl Queues {
    fn at(mut self, now: i64) -> Self {
        self.0.stamp(now);
        self
    }

    fn since(&self) -> Vec<Option<i64>> {
        self.0
            .entries(DEPLOY)
            .iter()
            .map(|entry| entry.since)
            .collect()
    }
}

#[test]
fn a_job_is_dated_by_when_it_started_waiting_then_running() {
    let waited = queue(1, 2).at(10).at(20);
    assert_eq!(waited.since(), [Some(10); 2]);
    assert_eq!(waited.finishes(1).at(30).since(), [Some(30)]);
}

#[test]
fn a_job_that_lost_contact_is_as_old_as_its_start() {
    let queue = queue(1, 1).at(30).loses(1, Possible).at(40);
    assert_eq!(queue.since(), [Some(30)]);
    assert_eq!(queue.0.entries("other").len(), 0);
}
