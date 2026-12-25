use super::*;
use crate::testing::{lines, working_set};
use Status::*;
use substate_protocol::github::{Kind, Pull, Review, Verdict};
use substate_protocol::{Lines, github::GitContext};

const HEALTH: &str = "substate/health/trunk";

fn session(name: &str) -> SessionId {
    SessionId(name.into())
}

fn files(paths: &[&str]) -> BTreeMap<String, Option<Vec<Lines>>> {
    paths
        .iter()
        .map(|p| ((*p).into(), Some(vec![lines(2, 6)])))
        .collect()
}

fn work(branch: &str, head: &str, paths: &[&str]) -> WorkingSet {
    WorkingSet {
        git: Some(GitContext {
            slug: "Org/Repo".into(),
            branch: Some(branch.into()),
            head: head.into(),
            upstream_head: None,
        }),
        ..working_set("local", "base", files(paths))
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
        at: None,
    })
}

fn record(state: &mut State, key: &str) -> Record {
    let records = state.operate(Operation::State {
        key: Some(key.into()),
    });
    assert_eq!(records.len(), 1);
    records.into_iter().next().unwrap()
}

fn restore(state: &State) -> State {
    let data = serde_json::to_string(state).unwrap();
    let copy = serde_json::from_str(&data).unwrap();
    assert_eq!(serde_json::to_string(&copy).unwrap(), data);
    let rows = State::rows(&copy).unwrap();
    let copy = State::from_rows(&rows).unwrap();
    assert_eq!(serde_json::to_string(&copy).unwrap(), data);
    copy
}

fn summary(events: &Deliveries) -> Vec<(&str, Kind)> {
    events
        .iter()
        .map(|(id, notice)| (id.0.as_str(), notice.kind))
        .collect()
}

/// A branch's health key: its value, and the branch and head a result is
/// about, which wakes the one session there.
fn health(state: &State, branch: &str) -> (String, Option<About>) {
    let keys = state.health_keys();
    let key = &keys[branch];
    (key.value.as_str().unwrap().into(), key.about.clone())
}

fn about(branch: &str, head: &str) -> Option<About> {
    Some(About::Head(branch.into(), head.into()))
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
            (id.0.as_str(), notice.path.as_deref().unwrap(), notice.lines)
        })
        .collect();
    // Only shared lines are advice: a shared file, a lockfile or a
    // different base alone is a path, which picks no one.
    assert_eq!(
        actual,
        [
            ("local", "code", Some(lines(2, 2))),
            ("local", "code", Some(lines(4, 6))),
        ]
    );
    assert!(state.apply(&change, 8, &active).is_empty());
    assert_eq!(record(&mut state, "substate/heads/trunk").position, 7);
    assert_eq!(record(&mut state, HEALTH).status, Unknown);
    assert_eq!(record(&mut state, "push/new").status, Pending);
}

#[test]
fn a_feature_result_is_about_its_head_and_tells_no_one_else() {
    let mut state = State::default();
    let active = Active::from([
        (session("target"), work("feature", "x", &["a"])),
        (session("branch"), work("other", "x", &["a"])),
    ]);
    assert!(
        state
            .apply(&push("feature", "base", "x", &[]), 1, &active)
            .is_empty()
    );
    assert_eq!(health(&state, "feature"), ("unknown".into(), None));
    for (position, status, time, expected) in [
        (2, Failed, 1000, "red"),
        // An older result cannot replace a newer one.
        (3, Passed, 999, "red"),
        (4, Failed, 1001, "red"),
        (5, Passed, 1002, "green"),
    ] {
        let told = state.apply(
            &check("feature", "x", "test", status, time),
            position,
            &active,
        );
        assert!(told.is_empty(), "at {position}");
        assert_eq!(
            health(&state, "feature"),
            (expected.into(), about("feature", "x"))
        );
    }
    assert_eq!(record(&mut state, "push/x").position, 5);
}

#[test]
fn a_branch_name_too_long_or_folded_onto_another_gets_no_keys() {
    let mut state = State::default();
    let active = Active::new();
    let long = format!("{}/{}", "a".repeat(90), "b".repeat(90));
    for (position, branch) in [(1, "Topic"), (2, "topic"), (3, long.as_str()), (4, "trunk")] {
        let head = format!("head{position}");
        state.apply(&push(branch, "base", &head, &[]), position, &active);
    }
    // Head and health keys are named alike: the first of two names that
    // fold together keeps the key.
    for keys in [state.head_keys(), state.health_keys()] {
        assert_eq!(keys.keys().collect::<Vec<_>>(), ["topic", "trunk"]);
        assert_eq!(keys["topic"].commit.as_deref(), Some("head1"));
    }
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
    // The early failure is red as soon as its head arrives: the session
    // sitting on it hears its health key, and no one else is built on it.
    assert!(
        state
            .apply(&push("trunk", "a", "b", &[]), 3, &active)
            .is_empty()
    );
    assert_eq!(health(&state, "trunk"), ("red".into(), about("trunk", "b")));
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

fn on(branch: &str, head: &str, base: &str) -> WorkingSet {
    let mut work = work(branch, head, &[]);
    work.base = base.into();
    work
}

#[test]
fn a_red_default_branch_tells_the_sessions_whose_work_descends_from_its_head() {
    let mut state = State::default();
    let mut active = Active::from([
        (session("owner"), on("trunk", "bad", "bad")),
        (session("above"), on("topic", "1", "bad")),
        (session("behind"), on("other", "2", "ok")),
    ]);
    state.apply(&push("trunk", "base", "ok", &[]), 1, &active);
    state.apply(&push("trunk", "ok", "bad", &[]), 2, &active);
    let red = state.apply(&check("trunk", "bad", "build", Failed, 1), 3, &active);
    // The session on the red head hears its health key; the one built on
    // it gets a note.
    assert_eq!(summary(&red), [("above", Kind::Red)]);
    assert_eq!(
        health(&state, "trunk"),
        ("red".into(), about("trunk", "bad"))
    );
    // A session that rebases onto the red head is told when it pushes.
    active.insert(session("behind"), on("other", "3", "bad"));
    let pushed = state.apply(&push("other", "2", "3", &[]), 4, &active);
    assert_eq!(summary(&pushed), [("behind", Kind::Red)]);
    let mut state = restore(&state);
    state.apply(&push("trunk", "bad", "fixed", &[]), 5, &active);
    let green = state.apply(&check("trunk", "fixed", "build", Passed, 2), 6, &active);
    assert_eq!(
        summary(&green),
        [("above", Kind::Green), ("behind", Kind::Green)]
    );
}

#[test]
fn an_ambiguous_failure_wakes_no_one_and_reads_red_until_fixed() {
    let mut state = State::default();
    let active = Active::from([
        (session("a"), on("trunk", "bad", "bad")),
        (session("b"), on("trunk", "bad", "bad")),
    ]);
    state.apply(&push("trunk", "base", "bad", &["changed"]), 1, &active);
    let red = state.apply(&check("trunk", "bad", "test", Failed, 1), 3, &active);
    // Two sessions at the head: neither owns it, both are told.
    assert_eq!(summary(&red), [("a", Kind::Red), ("b", Kind::Red)]);
    let mut state = restore(&state);
    assert_eq!(record(&mut state, HEALTH).status, Red);
    state.apply(&check("trunk", "bad", "test", Passed, 2), 12, &active);
    assert_eq!(record(&mut state, HEALTH).status, Green);
}

#[test]
fn rename_preserves_the_projection_and_revocation_clears_it() {
    let mut state = State::default();
    let active = Active::from([(session("a"), work("topic", "x", &["changed"]))]);
    let landed = state.apply(&push("trunk", "base", "head", &["changed"]), 1, &active);
    let prior = state.records(None);
    let mut renamed = fact(Change::Renamed);
    renamed.slug = "new/name".into();
    assert!(state.apply(&renamed, 2, &active).is_empty());
    assert_eq!(state.records(None), prior);
    assert_eq!(summary(&landed), [("a", Kind::Landed)]);
    state.apply(&fact(Change::Revoked), 3, &active);
    assert!(state.records(None).is_empty());
}

#[test]
fn returning_to_an_old_head_requires_fresh_checks() {
    let mut state = State::default();
    let active = Active::from([(session("a"), work("topic", "a", &[]))]);
    state.apply(&push("topic", "base", "a", &[]), 1, &active);
    state.apply(&check("topic", "a", "ci", Failed, 100), 2, &active);
    state.apply(&push("topic", "a", "b", &[]), 3, &active);
    assert!(
        state
            .apply(&push("topic", "b", "a", &[]), 4, &active)
            .is_empty()
    );
    assert_eq!(record(&mut state, "push/a").status, Pending);
    assert_eq!(health(&state, "topic"), ("unknown".into(), None));
    assert!(
        state
            .apply(&check("topic", "a", "ci", Failed, 99), 5, &active)
            .is_empty()
    );
    assert_eq!(health(&state, "topic"), ("unknown".into(), None));
    state.apply(&check("topic", "a", "ci", Passed, 101), 6, &active);
    assert_eq!(
        health(&state, "topic"),
        ("green".into(), about("topic", "a"))
    );
}

#[test]
fn a_head_stuck_on_another_branch_commit_moves_on_the_next_push() {
    let mut state = State::default();
    let active = Active::new();
    let head = |state: &mut State| record(state, "substate/heads/trunk").head;
    // Trunk's head was stored from a commit it never had; GitHub's push
    // of `a` was missed, so the chain from the stored head is broken.
    state.apply(&push("trunk", "base", "topic", &[]), 1, &active);
    state.apply(&push("trunk", "a", "b", &[]), 2, &active);
    assert_eq!(head(&mut state), "b");
    let mut state = restore(&state);
    state.apply(&push("trunk", "b", "c", &[]), 3, &active);
    assert_eq!(head(&mut state), "c");
    // Late deliveries of what the branch moved past cannot rewind it.
    for (late, position) in [("topic", 4), ("a", 5), ("b", 6)] {
        state.apply(&push("trunk", "base", late, &[]), position, &active);
        assert_eq!(head(&mut state), "c");
    }
}

#[test]
fn deleting_a_ref_clears_its_health_until_it_is_recreated() {
    let active = Active::from([(session("a"), work("trunk", "bad", &[]))]);
    let initial = push("trunk", "base", "bad", &[]);
    // Git's null ID: 40 zeros, or 64 in a SHA-256 repository.
    for zero in ["0".repeat(40), "0".repeat(64)] {
        let mut state = State::default();
        state.apply(&initial, 1, &active);
        state.apply(&check("trunk", "bad", "ci", Failed, 1), 2, &active);
        state.apply(&push("trunk", "bad", &zero, &[]), 3, &active);
        assert!(state.apply(&initial, 4, &active).is_empty());
        assert!(!state.health_keys().contains_key("trunk"));
        assert!(state.records(Some("substate/heads/trunk")).is_empty());
        assert_eq!(record(&mut state, "push/bad").status, Failed);
        state.apply(&push("trunk", &zero, "new", &[]), 5, &active);
        assert_eq!(record(&mut state, "substate/heads/trunk").head, "new");
    }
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
    assert_eq!(pinned[0], record(&mut state, "substate/heads/trunk"));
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
    // The session on the head hears its health key, at the push.
    assert!(
        state
            .apply(&push("trunk", "base", "bad", &[]), 2, &active)
            .is_empty()
    );
    assert_eq!(
        health(&state, "trunk"),
        ("red".into(), about("trunk", "bad"))
    );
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

fn review(id: u64, by: &str, verdict: Verdict) -> Fact {
    fact(Change::Review(Review {
        id,
        pull: 12,
        branch: "Topic/Login".into(),
        commit: "a".into(),
        by: by.into(),
        bot: by.ends_with("[bot]"),
        verdict,
        link: format!("https://github.com/o/r/pull/12#pullrequestreview-{id}"),
    }))
}

fn reviews(state: &State) -> Vec<(String, String, Option<About>)> {
    let keys = state.review_keys().into_iter();
    keys.map(|(key, held)| (key, held.value.as_str().unwrap().into(), held.about))
        .collect()
}

#[test]
fn a_verdict_by_a_person_wakes_and_comments_and_bots_only_note() {
    let mut state = State::default();
    let tell = |state: &mut State, fact: &Fact| {
        assert!(state.apply(fact, 1, &Active::new()).is_empty());
    };
    tell(&mut state, &review(5, "Casey", Verdict::ChangesRequested));
    // Neither takes the place of what a person said.
    tell(&mut state, &review(6, "Casey", Verdict::Commented));
    tell(
        &mut state,
        &review(7, "helper[bot]", Verdict::ChangesRequested),
    );
    let wake = Some(About::Branch("Topic/Login".into()));
    let note = Some(About::Note("Topic/Login".into()));
    let row = |by: &str, word: &str, about: &Option<About>| {
        (format!("topic/login/{by}"), word.to_owned(), about.clone())
    };
    assert_eq!(
        reviews(&restore(&state)),
        [
            row("casey", "changes requested", &wake),
            row("casey/comments", "commented", &note),
            row("helper-bot", "changes requested", &note),
        ]
    );
    // A late delivery of an earlier review, then a dismissal of another.
    tell(&mut state, &review(4, "Casey", Verdict::Approved));
    tell(&mut state, &review(4, "Casey", Verdict::Dismissed));
    assert_eq!(reviews(&state)[0].1, "changes requested");
    tell(&mut state, &review(5, "Casey", Verdict::Dismissed));
    assert_eq!(reviews(&state)[0], row("casey", "dismissed", &None));
}

#[test]
fn only_falling_out_of_the_merge_queue_wakes_and_closing_clears() {
    let mut state = State::default();
    let mut place = |pull| {
        let change = Change::Pull {
            number: 12,
            branch: "topic".into(),
            state: pull,
            link: "https://github.com/o/r/pull/12".into(),
        };
        state.apply(&fact(change), 1, &Active::new());
        let held = state.merge_queue_keys().remove("topic")?;
        Some((held.value, held.detail, held.about))
    };
    assert_eq!(place(Pull::Queued), Some(("queued".into(), None, None)));
    assert_eq!(
        place(Pull::Left("ci failure".into())),
        Some((
            "left".into(),
            Some("ci failure".into()),
            Some(About::Branch("topic".into()))
        ))
    );
    assert_eq!(place(Pull::Closed), None);
}

#[test]
fn a_red_branch_says_where_a_check_failed_until_it_recovers() {
    let mut state = State::default();
    let failed = |at: Option<&str>| {
        fact(Change::Check {
            branch: "topic".into(),
            head: "a".into(),
            name: "test".into(),
            status: Status::Failed,
            updated_at: 1,
            at: at.map(Into::into),
        })
    };
    state.apply(&push("topic", "0", "a", &[]), 1, &Active::new());
    state.apply(&failed(Some("src/app.rs line 42")), 2, &Active::new());
    let detail = |state: &State| state.health_keys()["topic"].detail.clone();
    assert_eq!(detail(&restore(&state)).unwrap(), "src/app.rs line 42");
    let passed = check("topic", "a", "test", Status::Passed, 2);
    state.apply(&passed, 3, &Active::new());
    assert_eq!(detail(&state), None);
}
