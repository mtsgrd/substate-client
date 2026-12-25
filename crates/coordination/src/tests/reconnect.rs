//! What reaches a session that reads late, and what a replay decides again.
use super::whole_file::file_order;
use super::*;
use substate_protocol::{ReportId, Signal, WorkingSet};
use substate_testkit::{FILE, Unknown, Work, lines, pushed, work};

/// `waiter` waits for `first`, and then a third's lines can't be compared.
fn third_joined(third: WorkingSet) -> Team {
    let two = team().pushes("first", 1..=5).pushes("waiter", 1..=5);
    two.reports("third", third)
}

fn incomparable() -> [WorkingSet; 2] {
    [pushed(Unknown), pushed(1..=5).on("other")]
}

#[test]
fn an_order_on_the_whole_file_reaches_a_late_reader_beside_the_lines() {
    let first = [(3, Continue, None), (3, Continue, Some(lines(1..=5)))];
    for third in incomparable() {
        let team = third_joined(third);
        assert_eq!(team.unread("third"), [(3, Yield, None)]);
        assert_eq!(team.unread("first"), first);
    }
}

#[test]
fn a_third_that_reports_the_same_again_tells_no_one() {
    for third in incomparable() {
        let again = third_joined(third.clone()).reports("third", third);
        assert_eq!(again.told(), []);
    }
}

#[test]
fn a_late_reader_still_waits_while_the_first_is_in_the_file() {
    for third in incomparable() {
        let shrunk = third_joined(third).pushes("first", 2..=4);
        let waits = [(3, Yield, Some(lines(1..=5)))];
        assert_eq!(shrunk.unread("waiter"), waits);
    }
}

/// `a`, first of three, moves to another base, where its lines are new.
fn switched() -> Team {
    let two = team().pushes("a", 1..=6).pushes("b", 1..=10);
    let three = two.pushes("c", 4..=10);
    three.reports("a", pushed(1..=6).on("other"))
}

#[test]
fn a_base_switch_puts_the_switcher_behind_those_pushed_before_its_lines() {
    let told = [
        whole("a", Yield),
        on("c", Yield, 4..=10),
        on("b", Resume, 1..=10),
    ];
    assert_eq!(switched().told(), told);
}

#[test]
fn those_left_on_the_old_base_keep_their_order() {
    let without_a = switched().leaves("a");
    assert_eq!(without_a.told(), []);
    assert_eq!(without_a.leaves("b").told(), [on("c", Resume, 4..=10)]);
}

/// `c` shares `a`'s commit, its lines unknown. `b` is between them.
fn copy_of_unknown_lines() -> Team {
    let two = team().commits("a", '1', 1..=5).pushes("b", 2..=4);
    two.uncounted().commits("c", '1', Unknown)
}

#[test]
fn a_new_order_is_told_only_to_those_it_concerns() {
    let team = copy_of_unknown_lines();
    // `b` is told its lines again beside the news. `a` stays asleep.
    assert_eq!(team.told(), [on("b", Yield, 2..=4), whole("c", Yield)]);
    assert_eq!(team.tally().decisions, 2);
}

#[test]
fn losing_a_common_commit_meets_only_the_one_it_was_shared_with() {
    let edited = copy_of_unknown_lines().pushes("c", Unknown);
    let told = [
        whole("a", Continue),
        on("a", Continue, 2..=4),
        whole("c", Yield),
    ];
    assert_eq!(edited.told(), told);
}

#[test]
fn an_order_outlasts_another_that_came_and_went() {
    let gone = copy_of_unknown_lines().pushes("c", Unknown).leaves("c");
    assert_eq!(gone.told(), []);
    assert_eq!(gone.leaves("a").told(), [on("b", Resume, 2..=4)]);
}

// Journey: the order must hold as the lead goes round all 32 sessions, three times.
#[test]
fn leaders_leaving_and_returning_keep_one_order_without_extra_wakes() {
    let names: Vec<_> = (0..32).map(|i| format!("session-{i:02}")).collect();
    let mut team = names
        .iter()
        .fold(team(), |team, name| team.pushes(name, 1..=8));
    for turn in 0..3 * names.len() {
        let [leaving, next] = [turn, turn + 1].map(|i| names[i % names.len()].as_str());
        let rest = names.iter().filter(|name| *name != leaving);
        let told = rest.map(|name| on(name, if name == next { Resume } else { Yield }, 1..=8));
        team = team.leaves(leaving);
        assert_eq!(team.told(), told.collect::<Vec<_>>());
        assert_eq!(team.sees(leaving), []);
        team = team.pushes(leaving, 1..=8);
        assert_eq!(team.told(), [on(leaving, Yield, 1..=8)]);
        assert_eq!(team.sees(next), [on(next, Continue, 1..=8)]);
    }
}

/// `c` contests more of `a`'s lines than `b` does.
fn wider() -> Team {
    let two = team().pushes("a", 1..=10).pushes("b", 3..=7);
    two.pushes("c", 1..=9)
}

#[test]
fn a_new_waiter_only_alerts_the_leader_on_newly_contested_lines() {
    let told = [
        on("a", Continue, 1..=2),
        on("a", Continue, 8..=9),
        on("c", Yield, 1..=9),
    ];
    assert_eq!(wider().told(), told);
}

/// `c` left `b`'s lines for a while.
fn away_and_back() -> Team {
    wider().pushes("c", [1..=2, 8..=9]).pushes("c", 1..=9)
}

#[test]
fn a_waiter_moving_away_and_back_disturbs_no_one_else() {
    assert_eq!(wider().pushes("c", [1..=2, 8..=9]).told(), []);
    assert_eq!(away_and_back().told(), [on("c", Yield, 3..=7)]);
    assert_eq!(away_and_back().sees("a"), [on("a", Continue, 1..=9)]);
}

#[test]
fn a_leader_leaving_frees_only_what_no_one_else_holds() {
    let team = away_and_back().leaves("a");
    let told = [
        on("b", Resume, 3..=7),
        on("c", Resume, 1..=2),
        on("c", Yield, 3..=7),
        on("c", Resume, 8..=9),
    ];
    assert_eq!(team.told(), told);
    assert_eq!(team.leaves("b").told(), [on("c", Resume, 3..=7)]);
}

fn unknown_pair() -> Team {
    team().pushes("a", Unknown).pushes("b", Unknown)
}

#[test]
fn unknown_lines_wake_each_newcomer_once_each_time_it_comes() {
    for before in [
        unknown_pair(),
        unknown_pair().pushes("c", Unknown).leaves("c"),
    ] {
        let joined = before.uncounted().pushes("c", Unknown);
        assert_eq!(joined.told(), [whole("c", Yield)]);
        assert_eq!(joined.leaves("c").told(), []);
    }
}

#[test]
fn a_newcomer_is_one_decision() {
    let joined = unknown_pair().uncounted().pushes("c", Unknown);
    assert_eq!(joined.tally().decisions, 1);
}

#[test]
fn unknown_lines_are_ordered_until_the_last_peer_leaves() {
    let alone = unknown_pair().leaves("b");
    assert_eq!((alone.told(), alone.sees("a")), (vec![], vec![]));
    assert_eq!(alone.pushes("b", Unknown).told(), file_order());
}

/// `c` and `d` each pushed from a base of their own, behind `a` and `b`.
fn on_bases_of_their_own() -> Team {
    let two = team().pushes("a", 1..=5).pushes("b", 1..=5);
    let three = two.reports("c", pushed(1..=5).on("other-3"));
    three.reports("d", pushed(1..=5).on("other-4"))
}

#[test]
fn a_newcomer_on_a_base_of_its_own_is_the_only_one_told() {
    assert_eq!(on_bases_of_their_own().told(), [whole("d", Yield)]);
}

#[test]
fn switching_base_hands_the_whole_file_to_the_next_one_pushed() {
    let moved = pushed(1..=5).on("other-5");
    let team = on_bases_of_their_own().reports("a", moved);
    assert_eq!(team.unread("a"), [(5, Yield, None)]);
    assert_eq!(team.unread("b"), [(5, Resume, Some(lines(1..=5)))]);
}

#[test]
fn the_same_snapshot_has_two_possible_owners() {
    // The latest reports are identical. Only the one between them tells
    // whether `a` kept the lines it shares with `b`.
    for (between, a, b) in [(9..=40, Continue, Yield), (10..=29, Yield, Continue)] {
        let two = team().pushes("a", 10..=40).pushes("b", 30..=60);
        let team = two.pushes("a", between).pushes("a", 10..=40);
        assert_eq!(team.sees("a"), [on("a", a, 30..=40)]);
        assert_eq!(team.sees("b"), [on("b", b, 30..=40)]);
    }
}

#[test]
fn a_signal_says_all_there_is_to_know_and_no_more() {
    let team = team().pushes("a", 10..=40).pushes("b", 30..=60);
    let signal = |advice| Signal {
        position: 2,
        report: ReportId("2".into()),
        advice,
        path: FILE.into(),
        lines: Some(lines(30..=40)),
        other: None,
        branch: None,
        repeat: false,
        rebase: false,
        // `a`'s branch is pushed, so the yield to it says so.
        pushed: advice == Yield,
        waiting: false,
        build_on: None,
    };
    assert_eq!(team.heard_one("a"), signal(Continue));
    assert_eq!(team.heard_one("b"), signal(Yield));
}

/// Each step's deliveries, from this team on.
fn deliveries(team: Team, steps: &[(String, WorkingSet)]) -> Vec<Vec<Event>> {
    let told = steps.iter().scan(team, |team, (name, work)| {
        *team = team.clone().reports(name, work.clone());
        Some(team.told())
    });
    told.collect()
}

#[test]
fn a_replay_from_saved_reports_decides_the_rest_as_it_was_decided_live() {
    let step = |name: &str, work| (String::from(name), work);
    let steps = [
        step("b", pushed(30..=60)),
        step("a", pushed(10..=40)),
        step("b", pushed(41..=60)),
        step("b", pushed(30..=60)),
        step("a", work()),
    ];
    let live = deliveries(team(), &steps);
    for checkpoint in 0..=steps.len() {
        let saved = serde_json::to_vec(&steps[..checkpoint]).unwrap();
        let read: Vec<(String, WorkingSet)> = serde_json::from_slice(&saved).unwrap();
        let replayed = read
            .into_iter()
            .fold(team(), |team, (name, work)| team.reports(&name, work));
        assert_eq!(
            deliveries(replayed, &steps[checkpoint..]),
            live[checkpoint..]
        );
    }
}
