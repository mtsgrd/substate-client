use super::*;
use Status::*;
use substate_protocol::{Lines, ReportId, github::GitContext};

const HEALTH: &str = "branch/trunk/health";

fn session(name: &str) -> SessionId {
    SessionId(name.into())
}

fn lines(start: u32, end: u32) -> Lines {
    Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    }
}

fn files(paths: &[&str]) -> BTreeMap<String, Option<Vec<Lines>>> {
    paths
        .iter()
        .map(|p| ((*p).into(), Some(vec![lines(2, 6)])))
        .collect()
}

fn work(branch: &str, head: &str, paths: &[&str]) -> WorkingSet {
    WorkingSet {
        repository_name: None,
        task_title: None,
        session_name: None,
        insertions: Default::default(),
        cherry_picks: Default::default(),
        bases: BTreeMap::new(),
        origins: BTreeMap::new(),
        git: Some(GitContext {
            slug: "Org/Repo".into(),
            branch: Some(branch.into()),
            head: head.into(),
            upstream_head: None,
        }),
        report: ReportId("local".into()),
        base: "base".into(),
        files: files(paths),
    }
}

fn fact(change: Change) -> Fact {
    Fact {
        repository_id: 1,
        installation_id: 2,
        slug: "org/repo".into(),
        default_branch: "trunk".into(),
        change,
    }
}

fn push(branch: &str, before: &str, head: &str, paths: &[&str]) -> Fact {
    fact(Change::Push {
        branch: branch.into(),
        before: before.into(),
        head: head.into(),
        files: files(paths),
    })
}

fn check(branch: &str, head: &str, name: &str, status: Status, updated_at: u64) -> Fact {
    fact(Change::Check {
        branch: branch.into(),
        head: head.into(),
        name: name.into(),
        status,
        updated_at,
    })
}

fn record(state: &mut State, key: &str) -> Record {
    let records = state
        .operate(
            &session("reader"),
            Operation::State {
                key: Some(key.into()),
            },
            999,
        )
        .unwrap();
    assert_eq!(records.len(), 1);
    records.into_iter().next().unwrap()
}

fn restore(state: &State) -> State {
    let data = serde_json::to_string(state).unwrap();
    let copy = serde_json::from_str(&data).unwrap();
    assert_eq!(serde_json::to_string(&copy).unwrap(), data);
    copy
}

fn summary(events: &Deliveries) -> Vec<(&str, Kind, bool)> {
    events
        .iter()
        .map(|(id, notice)| (id.0.as_str(), notice.kind, notice.wake))
        .collect()
}

#[test]
fn landing_wakes_only_comparable_shared_lines_and_skips_own_push() {
    let mut state = State::default();
    let mut local = work(
        "topic",
        "other",
        &["code", "Cargo.lock", "unknown", "disjoint"],
    );
    local
        .files
        .insert("code".into(), Some(vec![lines(1, 2), lines(4, 8)]));
    local
        .files
        .insert("disjoint".into(), Some(vec![lines(7, 9)]));
    local.files.insert("unknown".into(), None);
    let mut fork = local.clone();
    fork.git.as_mut().unwrap().slug = "fork/repo".into();
    let mut shifted = work("other", "xyz", &["code"]);
    shifted.base = "older".into();
    let active = Active::from([
        (session("local"), local),
        (session("self"), work("trunk", "new", &["code"])),
        (session("unrelated"), work("topic", "else", &["other"])),
        (session("fork"), fork),
        (session("shifted"), shifted),
    ]);
    let change = push(
        "trunk",
        "base",
        "new",
        &["code", "Cargo.lock", "disjoint", "unknown"],
    );
    let events = state.apply(&change, 7, &active);
    let actual: Vec<_> = events
        .iter()
        .map(|(id, notice)| {
            assert_eq!((notice.kind, notice.position), (Kind::Landed, 7));
            assert_eq!(notice.wake, notice.lines.is_some());
            (id.0.as_str(), notice.path.as_deref().unwrap(), notice.lines)
        })
        .collect();
    assert_eq!(
        actual,
        [
            ("local", "Cargo.lock", None),
            ("local", "code", Some(lines(2, 2))),
            ("local", "code", Some(lines(4, 6))),
            ("local", "disjoint", None),
            ("local", "unknown", None),
            ("shifted", "code", None),
        ]
    );
    assert!(state.apply(&change, 8, &active).is_empty());
    assert_eq!(record(&mut state, "branch/trunk/head").position, 7);
    assert_eq!(record(&mut state, HEALTH).status, Unknown);
    assert_eq!(record(&mut state, "push/new").status, Pending);
}

#[test]
fn only_the_unique_current_feature_head_gets_checks() {
    let mut state = State::default();
    let mut active = Active::from([
        (session("target"), work("feature", "x", &["a"])),
        (session("branch"), work("other", "x", &["a"])),
        (session("head"), work("feature", "other", &["a"])),
    ]);
    assert!(
        state
            .apply(&push("feature", "base", "x", &["a"]), 1, &active)
            .is_empty()
    );
    let failure = state.apply(&check("feature", "x", "test", Failed, 1000), 2, &active);
    assert_eq!(summary(&failure), [("target", Kind::Failed, true)]);
    assert!(
        state
            .apply(&check("feature", "x", "test", Passed, 999), 3, &active)
            .is_empty()
    );
    assert!(
        state
            .apply(&check("feature", "x", "test", Failed, 1001), 4, &active)
            .is_empty()
    );
    assert_eq!(record(&mut state, "push/x").position, 2);
    let pass = state.apply(&check("feature", "x", "test", Passed, 1002), 5, &active);
    assert_eq!(summary(&pass), [("target", Kind::Passed, false)]);
    let replay = state.current(vec![failure[0].1.clone(), pass[0].1.clone()]);
    assert_eq!(replay, [pass[0].1.clone()]);
    active.insert(session("second"), work("feature", "x", &[]));
    assert!(
        state
            .apply(&check("feature", "x", "test", Failed, 1003), 6, &active)
            .is_empty()
    );
    assert_eq!(record(&mut state, "push/x").status, Failed);
    assert!(state.records(Some("branch/feature/head")).is_empty());
}

#[test]
fn checks_may_precede_a_push_but_cannot_advance_or_rewind_the_head() {
    let active = Active::from([(session("target"), work("trunk", "b", &[]))]);
    let mut state = State::default();
    state.apply(&push("trunk", "base", "a", &[]), 1, &active);
    assert!(
        state
            .apply(&check("trunk", "b", "test", Failed, 12), 2, &active)
            .is_empty()
    );
    assert_eq!(record(&mut state, HEALTH).head, "a");
    let mut state = restore(&state);
    let red = state.apply(&push("trunk", "a", "b", &[]), 3, &active);
    assert_eq!(summary(&red), [("target", Kind::Red, true)]);
    assert_eq!(record(&mut state, HEALTH).status, Red);
    assert!(
        state
            .apply(&push("trunk", "base", "a", &[]), 4, &active)
            .is_empty()
    );
    assert!(
        state
            .apply(&check("trunk", "a", "test", Passed, 999), 5, &active)
            .is_empty()
    );
    assert_eq!(record(&mut state, "push/a").status, Passed);
    assert_eq!(record(&mut state, HEALTH).head, "b");
    assert_eq!(record(&mut state, HEALTH).status, Red);
    state.apply(&push("trunk", "b", "c", &[]), 6, &active);
    assert_eq!(record(&mut state, HEALTH).status, Unknown);
    assert!(state.current(vec![red[0].1.clone()]).is_empty());
}

#[test]
fn green_requires_all_named_checks_and_conflicting_timestamps_are_uncertain() {
    let mut state = State::default();
    let active = Active::new();
    state.apply(&push("trunk", "base", "a", &[]), 1, &active);
    for (position, name, status, time, expected) in [
        (2, "lint", Pending, 50, Unknown),
        (3, "unit", Passed, 100, Unknown),
        (4, "lint", Passed, 60, Green),
        (5, "lint", Failed, 60, Unknown),
        (6, "lint", Failed, 61, Red),
        (7, "unit", Passed, 500, Red),
        (8, "lint", Passed, 62, Green),
    ] {
        state.apply(&check("trunk", "a", name, status, time), position, &active);
        assert_eq!(record(&mut state, HEALTH).status, expected, "at {position}");
    }
}

#[test]
fn failure_uses_changes_since_green_and_recovery_only_notifies_informed_sessions() {
    let mut state = State::default();
    let mut active = Active::from([
        (session("old"), work("topic", "1", &["old"])),
        (session("early"), work("topic", "2", &["a"])),
        (session("late"), work("topic", "3", &["b"])),
        (session("owner"), work("trunk", "bad", &[])),
        (session("other"), work("topic", "4", &[])),
    ]);
    state.apply(&push("trunk", "base", "ok", &["old"]), 1, &active);
    state.apply(&check("trunk", "ok", "build", Passed, 1), 2, &active);
    state.apply(&push("trunk", "ok", "next", &["a"]), 3, &active);
    state.apply(&push("trunk", "next", "bad", &["b"]), 4, &active);
    let events = state.apply(&check("trunk", "bad", "build", Failed, 2), 5, &active);
    assert_eq!(
        summary(&events),
        [
            ("early", Kind::Red, false),
            ("late", Kind::Red, false),
            ("owner", Kind::Red, true),
        ]
    );
    let mut state = restore(&state);
    active.insert(session("early"), work("topic", "2", &["elsewhere"]));
    active.insert(session("other"), work("topic", "4", &["b"]));
    state.retire(&session("late"));
    state.apply(&push("trunk", "bad", "fixed", &[]), 6, &active);
    let recovery = state.apply(&check("trunk", "fixed", "build", Passed, 3), 7, &active);
    assert_eq!(
        summary(&recovery),
        [("early", Kind::Green, false), ("owner", Kind::Green, false),]
    );
    assert_eq!(
        state.current(vec![events[0].1.clone(), recovery[0].1.clone()]),
        [recovery[0].1.clone()]
    );
}

#[test]
fn ambiguous_failure_has_no_responsible_session_but_can_have_a_volunteer() {
    let mut state = State::default();
    let first = session("a");
    let second = session("b");
    let active = Active::from([
        (first.clone(), work("trunk", "bad", &["changed"])),
        (second.clone(), work("trunk", "bad", &[])),
    ]);
    let take = || Operation::Take { key: HEALTH.into() };
    let release = || Operation::Release { key: HEALTH.into() };
    state.apply(&push("trunk", "base", "bad", &["changed"]), 1, &active);
    assert!(state.operate(&first, take(), 2).is_err());
    let red = state.apply(&check("trunk", "bad", "test", Failed, 1), 3, &active);
    assert_eq!(summary(&red), [("a", Kind::Red, false)]);
    let taken = state.operate(&first, take(), 4).unwrap();
    assert_eq!(taken[0].status, Red);
    assert_eq!(taken[0].holder.as_ref(), Some(&first));
    assert_eq!(taken[0].position, 4);
    let mut state = restore(&state);
    assert_eq!(state.operate(&first, take(), 5).unwrap(), taken);
    assert!(state.operate(&second, take(), 6).is_err());
    assert!(state.operate(&second, release(), 7).is_err());
    assert_eq!(state.current(vec![red[0].1.clone()]), [red[0].1.clone()]);
    assert!(
        state
            .operate(
                &first,
                Operation::Take {
                    key: "push/bad".into()
                },
                8
            )
            .is_err()
    );
    let released = state.operate(&first, release(), 9).unwrap();
    assert_eq!(released[0].holder, None);
    assert_eq!(released[0].status, Red);
    state.operate(&second, take(), 10).unwrap();
    state.retire(&second);
    assert_eq!(record(&mut state, HEALTH).holder, None);
    state.operate(&first, take(), 11).unwrap();
    state.apply(&check("trunk", "bad", "test", Passed, 2), 12, &active);
    let fixed = record(&mut state, HEALTH);
    assert_eq!(fixed.holder, None);
    assert_eq!(fixed.status, Green);
}

#[test]
fn rename_preserves_the_projection_and_revocation_invalidates_replay() {
    let mut state = State::default();
    let active = Active::from([(session("a"), work("topic", "x", &["changed"]))]);
    let landed = state.apply(&push("trunk", "base", "head", &["changed"]), 1, &active);
    let prior = state.records(None);
    let mut renamed = fact(Change::Renamed);
    renamed.slug = "new/name".into();
    assert!(state.apply(&renamed, 2, &active).is_empty());
    assert_eq!(state.records(None), prior);
    let pending = vec![landed[0].1.clone()];
    assert_eq!(state.current(pending.clone()), pending);
    state.apply(&fact(Change::Revoked), 3, &active);
    assert!(state.current(pending).is_empty());
    assert!(state.records(None).is_empty());
}

#[test]
fn returning_to_an_old_head_requires_fresh_checks() {
    let mut state = State::default();
    let active = Active::from([(session("a"), work("topic", "a", &[]))]);
    state.apply(&push("topic", "base", "a", &[]), 1, &active);
    let old = state.apply(&check("topic", "a", "ci", Failed, 100), 2, &active);
    state.apply(&push("topic", "a", "b", &[]), 3, &active);
    assert!(
        state
            .apply(&push("topic", "b", "a", &[]), 4, &active)
            .is_empty()
    );
    assert_eq!(record(&mut state, "push/a").status, Pending);
    assert!(state.current(vec![old[0].1.clone()]).is_empty());
    assert!(
        state
            .apply(&check("topic", "a", "ci", Failed, 99), 5, &active)
            .is_empty()
    );
    let latest = state.apply(&check("topic", "a", "ci", Passed, 101), 6, &active);
    assert_eq!(summary(&latest), [("a", Kind::Passed, false)]);
}

#[test]
fn deleting_a_ref_invalidates_current_advice_until_it_is_recreated() {
    let mut state = State::default();
    let active = Active::from([(session("a"), work("trunk", "bad", &[]))]);
    let zero = "0".repeat(40);
    let initial = push("trunk", "base", "bad", &[]);
    state.apply(&initial, 1, &active);
    let failure = state.apply(&check("trunk", "bad", "ci", Failed, 1), 2, &active);
    state.apply(&push("trunk", "bad", &zero, &[]), 3, &active);
    assert!(state.apply(&initial, 4, &active).is_empty());
    assert!(state.current(vec![failure[0].1.clone()]).is_empty());
    assert!(state.records(Some("branch/trunk/head")).is_empty());
    assert_eq!(record(&mut state, "push/bad").status, Failed);
    state.apply(&push("trunk", &zero, "new", &[]), 5, &active);
    assert_eq!(record(&mut state, "branch/trunk/head").head, "new");
}

#[test]
fn dashboard_orders_default_pushes_by_ref_transition_even_after_late_checks() {
    let mut state = State::default();
    let active = Active::new();
    state.apply(&push("topic", "base", "a", &[]), 1, &active);
    state.apply(&check("topic", "a", "ci", Failed, 10), 2, &active);
    state.apply(&check("trunk", "future", "ci", Passed, 1), 3, &active);
    assert!(state.default_branch_records().is_empty());
    assert!(state.default_pushes(10).is_empty());
    state.apply(&push("trunk", "base", "a", &[]), 4, &active);
    state.apply(&push("trunk", "a", "z", &[]), 5, &active);
    state.apply(&check("trunk", "z", "ci", Failed, 11), 6, &active);
    state.apply(&check("trunk", "a", "ci", Passed, 12), 7, &active);
    let mut state = restore(&state);
    let rows = state.default_pushes(10);
    assert_eq!(
        rows,
        [
            (push_record("z", 6, Failed), Some(5)),
            (push_record("a", 7, Passed), Some(4))
        ]
    );
    assert_eq!(state.default_pushes(1), rows[..1]);
    assert!(state.default_pushes(0).is_empty());
    // The unqualified CLI key still reflects conflicting results across refs.
    assert_eq!(record(&mut state, "push/a").status, Unknown);
    let pinned = state.default_branch_records();
    assert_eq!(pinned[0], record(&mut state, "branch/trunk/head"));
    assert_eq!(pinned[1], record(&mut state, HEALTH));
    assert_eq!(pinned[1].status, Red);
}

#[test]
fn legacy_checks_cannot_supply_a_missing_push_time() {
    let mut state = State::default();
    let active = Active::new();
    state.apply(&push("trunk", "base", "old", &[]), 1, &active);
    state.apply(&push("trunk", "old", "new", &[]), 2, &active);
    state.apply(&check("trunk", "old", "ci", Passed, 10), 3, &active);
    let mut legacy = serde_json::to_value(state).unwrap();
    let pushes = legacy["branches"]["trunk"]["pushes"]
        .as_object_mut()
        .unwrap();
    for push in pushes.values_mut() {
        push.as_object_mut().unwrap().remove("push_position");
    }
    let mut state: State = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        state.default_pushes(2),
        [
            (push_record("new", 2, Unknown), Some(2)),
            (push_record("old", 3, Passed), None),
        ]
    );
    state.apply(&push("trunk", "new", "next", &[]), 4, &active);
    assert_eq!(state.default_pushes(3)[1].1, Some(2));
    state.apply(&push("trunk", "next", "old", &[]), 5, &active);
    let rows = restore(&state).default_pushes(10);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], (push_record("old", 5, Unknown), Some(5)));
    state.apply(&push("trunk", "old", &"0".repeat(40), &[]), 6, &active);
    assert!(state.default_branch_records().is_empty());
    assert!(state.default_pushes(10).is_empty());
}

#[test]
fn an_early_result_keeps_its_time_without_backdating_the_wake_or_a_retry() {
    let mut state = State::default();
    let active = Active::from([(session("target"), work("trunk", "bad", &[]))]);
    state.apply(&check("trunk", "bad", "ci", Failed, 100), 1, &active);
    let mut state = restore(&state);
    let red = state.apply(&push("trunk", "base", "bad", &[]), 2, &active);
    assert_eq!(red[0].1.position, 2);
    assert_eq!(record(&mut state, "push/bad").position, 2);
    assert_eq!(
        state.default_pushes(1),
        [(push_record("bad", 1, Failed), Some(2))]
    );
    state.apply(&push("trunk", "bad", "next", &[]), 3, &active);
    state.apply(&push("trunk", "next", "bad", &[]), 4, &active);
    assert_eq!(
        state.default_pushes(1),
        [(push_record("bad", 4, Unknown), Some(4))]
    );
    state.apply(&check("trunk", "bad", "ci", Passed, 101), 5, &active);
    assert_eq!(
        state.default_pushes(1),
        [(push_record("bad", 5, Passed), Some(4))]
    );
}

#[test]
fn dashboard_pending_requires_a_report_on_this_attempt() {
    let mut state = State::default();
    let active = Active::new();
    let result = |state: &State| state.default_pushes(1)[0].0.status;
    state.apply(&push("trunk", "base", "a", &[]), 1, &active);
    assert_eq!(result(&state), Unknown);
    state.apply(&check("trunk", "a", "ci", Pending, 50), 2, &active);
    assert_eq!(result(&state), Pending);
    state.apply(&push("trunk", "a", "b", &[]), 3, &active);
    state.apply(&push("trunk", "b", "a", &[]), 4, &active);
    let mut state = restore(&state);
    assert_eq!(result(&state), Unknown);
    assert_eq!(state.default_checks().count(), 0);
    state.apply(&check("trunk", "a", "ci", Pending, 51), 5, &active);
    assert_eq!(result(&state), Pending);
    state.apply(&check("trunk", "a", "ci", Unknown, 52), 6, &active);
    assert_eq!(result(&state), Unknown);
}
