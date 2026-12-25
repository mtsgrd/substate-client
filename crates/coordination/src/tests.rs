//! Who goes first on the same lines, and who is told what as that changes.
mod advice;
mod copies;
mod reconnect;
mod whole_file;

use crate::testing::{Event, Team, on, team, team_on, whole};
use Advice::*;
use substate_protocol::Advice;

fn pair(advice: Advice) -> [Event; 2] {
    [whole("a", advice), whole("b", advice)]
}

/// These sessions one behind the other on lines 1–10, as named.
fn line(names: &[&str]) -> Team {
    let join = |team: Team, name: &&str| team.pushes(name, 1..=10);
    names.iter().fold(team(), join)
}

#[test]
fn a_session_alone_in_a_file_hears_nothing() {
    let team = team().pushes("a", 1..=5);
    assert_eq!(team.told(), []);
}

#[test]
fn sessions_apart_in_a_file_note_each_other() {
    let team = team().pushes("a", 1..=5).pushes("b", 6..=10);
    assert_eq!(team.told(), pair(Note));
}

/// `a` on 1–5 and `b` on 6–10, until `a` takes `b`'s lines as well.
fn grown() -> Team {
    let apart = team().pushes("a", 1..=5).pushes("b", 6..=10);
    apart.pushes("a", 1..=10)
}

/// And until `b` takes `a`'s.
fn crossed() -> Team {
    grown().pushes("b", 1..=10)
}

#[test]
fn lines_added_do_not_inherit_the_age_of_the_file() {
    let told = [on("a", Yield, 6..=10), on("b", Continue, 6..=10)];
    assert_eq!(grown().told(), told);
}

#[test]
fn two_can_each_go_first_on_lines_of_their_own() {
    let told = [on("a", Continue, 1..=5), on("b", Yield, 1..=5)];
    assert_eq!(crossed().told(), told);
}

#[test]
fn dropping_lines_while_still_in_the_file_frees_no_one() {
    let team = crossed().pushes("a", [1..=3, 9..=10]);
    assert_eq!(team.told(), []);
}

/// `a` left lines 4–8 for a while, and is back on them.
fn returned() -> Team {
    let left = crossed().pushes("a", [1..=3, 9..=10]);
    left.pushes("a", 1..=10)
}

#[test]
fn lines_added_back_are_newer_than_they_were() {
    let told = [on("a", Yield, 4..=8), on("b", Continue, 4..=8)];
    assert_eq!(returned().told(), told);
}

#[test]
fn a_landing_frees_every_line_waited_for() {
    let team = returned().lands("b");
    assert_eq!(team.told(), [on("a", Resume, 4..=10)]);
}

const LAST: u32 = u32::MAX;

/// Ranges out of order, twice over and up to the last line there can be.
fn scattered() -> Team {
    let ranges = [LAST..=LAST, 1..=2, 7..=9, 6..=8, 1..=2];
    team().pushes("a", ranges).pushes("b", 2..=LAST)
}

#[test]
fn all_intersections_are_told_in_order_and_merged() {
    let told = |name, advice| [2..=2, 6..=9, LAST..=LAST].map(|range| on(name, advice, range));
    let both = [told("a", Continue), told("b", Yield)].concat();
    assert_eq!(scattered().told(), both);
}

#[test]
fn the_same_lines_said_another_way_are_no_news() {
    let team = scattered().pushes("a", [1..=2, 6..=9, LAST..=LAST]);
    assert_eq!(team.told(), []);
    assert_eq!(team.pushes("b", [10..=LAST, 2..=9]).told(), []);
}

/// `z`, `b` and `a` in that order, which is not the order of their names.
fn three() -> Team {
    let two = team().pushes("z", 1..=10).pushes("b", 1..=7);
    two.pushes("a", 1..=10)
}

#[test]
fn the_first_is_told_only_of_lines_newly_contested() {
    let told = [on("a", Yield, 1..=10), on("z", Continue, 8..=10)];
    assert_eq!(three().told(), told);
}

#[test]
fn only_the_first_that_remains_goes_on() {
    let told = [
        on("a", Yield, 1..=7),
        on("a", Resume, 8..=10),
        on("b", Resume, 1..=7),
    ];
    assert_eq!(three().lands("z").told(), told);
}

#[test]
fn the_last_goes_on_once_all_ahead_have_landed() {
    let team = three().lands("z").lands("b");
    assert_eq!(team.told(), [on("a", Resume, 1..=7)]);
}

#[test]
fn a_waiter_that_leaves_changes_nothing_for_others() {
    let team = line(&["a", "b", "c", "d"]).leaves("b");
    assert_eq!(team.told(), []);
}

/// `a` was first of three, and has left.
fn left() -> Team {
    line(&["a", "c", "d"]).leaves("a")
}

#[test]
fn when_the_first_leaves_the_rest_wait_for_the_next() {
    let told = [on("c", Resume, 1..=10), on("d", Yield, 1..=10)];
    assert_eq!(left().told(), told);
}

#[test]
fn leaving_twice_tells_no_one() {
    assert_eq!(left().leaves("a").told(), []);
}

#[test]
fn a_session_that_returns_starts_at_the_back() {
    let team = left().pushes("a", 1..=10);
    assert_eq!(team.told(), [on("a", Yield, 1..=10)]);
    assert_eq!(team.sees("c"), [on("c", Continue, 1..=10)]);
}

#[test]
fn those_who_stayed_go_before_one_who_returned() {
    let team = left().pushes("a", 1..=10).leaves("c");
    let told = [on("a", Yield, 1..=10), on("d", Resume, 1..=10)];
    assert_eq!(team.told(), told);
}

#[test]
fn reporting_the_same_again_says_nothing() {
    let team = line(&["z", "a"]).pushes("a", 1..=10);
    assert_eq!(team.told(), []);
}

/// `a` lands. `b`, told to wait before, is next, and `c` waits behind it.
/// Neither of them has pushed.
fn a_landed_ahead_of_two() -> Team {
    let two = team().pushes("a", 1..=10).edits("b", 5..=8);
    two.edits("c", 6..=7).lands("a")
}

#[test]
fn one_still_editing_waits_behind_those_told_to_wait_before_it() {
    let team = line(&["a"]).pushes("b", 5..=8).edits("c", 6..=7);
    assert_eq!(team.told(), [on("c", Yield, 6..=7)]);
}

#[test]
fn a_session_told_to_wait_keeps_its_place_until_its_turn() {
    let told = [on("b", Resume, 5..=8), on("c", Yield, 6..=7)];
    assert_eq!(a_landed_ahead_of_two().told(), told);
}

#[test]
fn a_waiter_hears_that_the_branch_ahead_is_not_pushed_yet() {
    let signal = a_landed_ahead_of_two().heard_one("c");
    assert!(!signal.pushed, "{signal:?}");
}

#[test]
fn a_waiter_is_woken_to_build_on_the_branch_ahead_once_it_is_pushed() {
    let team = a_landed_ahead_of_two().pushes("b", 5..=8);
    let signal = team.heard_one("c");
    assert_eq!(team.told(), [on("c", Yield, 6..=7)]);
    assert!(signal.pushed && !signal.repeat, "{signal:?}");
}

#[test]
fn finished_work_pushed_from_behind_an_unpushed_branch_goes_first() {
    let team = a_landed_ahead_of_two().pushes("c", 6..=7);
    let b = team.heard_one("b");
    assert_eq!(team.told(), [on("b", Yield, 6..=7), on("c", Resume, 6..=7)]);
    assert!(b.pushed && !b.waiting && !b.repeat, "{b:?}");
}

#[test]
fn a_waiter_still_editing_waits_only_where_the_first_is() {
    let team = team().pushes("a", 1..=4).edits("b", [3..=4, 20..=21]);
    let told = [on("a", Continue, 3..=4), on("b", Yield, 3..=4)];
    assert_eq!(team.told(), told);
}

#[test]
fn a_pushed_branch_goes_ahead_of_a_session_that_waited_elsewhere_in_the_file() {
    let waiting = team().pushes("a", 1..=4).edits("b", [3..=4, 20..=21]);
    // `b` still waits for `a`: CI lands `c` first, so it leads there.
    let team = waiting.pushes("c", 20..=21);
    let told = [
        whole("a", Note),
        on("b", Yield, 20..=21),
        whole("c", Note),
        on("c", Continue, 20..=21),
    ];
    assert_eq!(team.told(), told);
}

fn both_editing() -> Team {
    team().edits("a", 1..=10).edits("b", 5..=8)
}

#[test]
fn editing_alone_orders_no_one() {
    assert_eq!(both_editing().told(), pair(Note));
}

#[test]
fn the_first_to_push_goes_first() {
    let team = both_editing().pushes("b", 5..=8);
    let told = [on("a", Yield, 5..=8), on("b", Continue, 5..=8)];
    assert_eq!(team.told(), told);
}

#[test]
fn pushing_second_leaves_the_order_as_it_is() {
    let team = both_editing().pushes("b", 5..=8).pushes("a", 1..=10);
    assert_eq!(team.told(), []);
}

#[test]
fn editing_a_pushed_branch_again_gives_up_its_place() {
    let both_pushed = both_editing().pushes("b", 5..=8).pushes("a", 1..=10);
    let team = both_pushed.edits("b", 5..=8);
    let told = [on("a", Resume, 5..=8), on("b", Yield, 5..=8)];
    assert_eq!(team.told(), told);
}

/// `c` waits for `a` on lines 1–5 and for `b` on 6–10.
fn behind_two() -> Team {
    let two = team().pushes("a", 1..=5).pushes("b", 6..=10);
    two.pushes("c", 1..=10)
}

#[test]
fn adjacent_ranges_can_have_different_leaders() {
    let told = [
        on("a", Continue, 1..=5),
        on("b", Continue, 6..=10),
        on("c", Yield, 1..=5),
        on("c", Yield, 6..=10),
    ];
    assert_eq!(behind_two().told(), told);
}

#[test]
fn adjacent_ranges_with_different_leaders_clear_independently() {
    let one_left = behind_two().leaves("b");
    assert_eq!(one_left.told(), [on("c", Resume, 6..=10)]);
    assert_eq!(one_left.leaves("a").told(), [on("c", Resume, 1..=5)]);
}

/// `b` waits for `a` on lines 4–5, which `a` has since dropped.
fn moved_off() -> Team {
    let waiting = team().pushes("a", 1..=5).edits("b", 4..=10);
    waiting.pushes("a", 1..=3)
}

#[test]
fn moving_off_the_disputed_lines_keeps_the_waiter_in_line() {
    assert_eq!(moved_off().told(), []);
}

#[test]
fn a_pushed_waiter_goes_first_on_lines_added_back() {
    let waiting = team().pushes("a", 1..=5).pushes("b", 4..=10);
    let team = waiting.pushes("a", 1..=3).pushes("a", 1..=5);
    let told = [on("a", Yield, 4..=5), on("b", Resume, 4..=10)];
    assert_eq!(team.told(), told);
}

#[test]
fn a_waiter_still_editing_is_not_woken_as_the_lines_come_back() {
    let told = moved_off().pushes("a", 1..=5).heard("b");
    assert!(told.iter().all(|signal| signal.repeat), "{told:?}");
}

#[test]
fn a_waiter_goes_on_once_the_one_ahead_leaves_the_file() {
    let back = moved_off().pushes("a", 1..=5).lands("a");
    assert_eq!(back.told(), [on("b", Resume, 4..=5)]);
    // Leaving from elsewhere in the file frees it just the same.
    assert_eq!(moved_off().lands("a").told(), [on("b", Resume, 4..=10)]);
}

#[test]
fn a_view_shows_both_sides_of_each_order() {
    let team = team().pushes("b", 3..=5).pushes("a", 1..=5);
    let team = team.pushes("b", 1..=5);
    let a = [on("a", Continue, 1..=2), on("a", Yield, 3..=5)];
    let b = [on("b", Yield, 1..=2), on("b", Continue, 3..=5)];
    assert_eq!((team.sees("a"), team.sees("b")), (a.into(), b.into()));
}

#[test]
fn a_view_is_empty_for_a_stranger_and_once_nothing_is_contested() {
    let team = line(&["b", "a"]).leaves("b");
    let views = ["a", "b", "stranger"].map(|name| team.sees(name));
    assert_eq!(views, [const { Vec::new() }; 3]);
}
