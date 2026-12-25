//! Lines that can't be compared, for want of ranges or a common base, order
//! the file as one stretch.
use super::*;
use substate_protocol::WorkingSet;
use substate_testkit::{FILE, Unknown, Work, editing, files, pushed, work};

/// `a` goes first on the whole file, and `b` waits for it.
pub fn file_order() -> [Event; 2] {
    [whole("a", Continue), whole("b", Yield)]
}

#[test]
fn a_file_no_commit_changed_between_two_bases_compares_line_by_line() {
    let a = team().reports("a", pushed(1..=10).since('a'));
    for (last_changed, range, told) in [
        ('a', 40..=50, pair(Note)),
        (
            'a',
            5..=8,
            [on("a", Continue, 5..=8), on("b", Yield, 5..=8)],
        ),
        ('b', 5..=8, file_order()),
    ] {
        let b = pushed(range).on("later").since(last_changed);
        assert_eq!(a.clone().reports("b", b).told(), told);
    }
}

/// `a`'s branch says where its lines 10–12 are at a later commit, `b`.
fn mapped() -> Team {
    let a = pushed(10..=12).since('a').rebased('b', 12..=14);
    team().reports("a", a)
}

#[test]
fn ranges_rebased_onto_a_later_base_compare_there() {
    for (last_changed, line, told) in [
        ('b', 30..=30, pair(Note)),
        (
            'b',
            13..=13,
            [on("a", Continue, 13..=13), on("b", Yield, 13..=13)],
        ),
        ('c', 23..=23, file_order()),
    ] {
        let b = pushed(line).on("later").since(last_changed);
        assert_eq!(mapped().reports("b", b).told(), told);
    }
}

#[test]
fn ranges_rebased_again_keep_their_age() {
    let ahead = mapped().reports("b", pushed(23..=23).on("later").since('c'));
    let a = pushed(10..=12).since('a').rebased('c', 22..=24);
    let told = [on("a", Continue, 23..=23), on("b", Yield, 23..=23)];
    assert_eq!(ahead.reports("a", a).told(), told);
}

/// `b`, next in line and still editing, rebases onto a main that `c`, which
/// waits for it, is not on yet.
fn next_rebased() -> Team {
    let next = a_landed_ahead_of_two();
    next.reports("b", editing(5..=8).on("main with a"))
}

#[test]
fn the_next_in_line_goes_first_on_the_whole_file_while_it_rebases() {
    let told = [whole("b", Continue), whole("c", Yield)];
    assert_eq!(next_rebased().told(), told);
}

#[test]
fn a_place_in_line_outlasts_a_rebase() {
    let team = next_rebased().reports("c", editing(6..=7).on("main with a"));
    let told = [on("b", Continue, 6..=7), on("c", Yield, 6..=7)];
    assert_eq!(team.told(), told);
}

/// `a`, ahead of `b` on lines 1–10, reports this instead.
fn first_reports(uncertain: WorkingSet) -> Team {
    line(&["a", "b"]).reports("a", uncertain)
}

#[test]
fn unknown_lines_keep_their_place_and_lines_on_another_base_are_new() {
    let new = [whole("a", Yield), on("b", Resume, 1..=10)];
    assert_eq!(first_reports(pushed(Unknown)).told(), file_order());
    assert_eq!(first_reports(pushed(1..=10).on("other")).told(), new);
}

#[test]
fn staying_uncertain_is_no_news() {
    for uncertain in [pushed(Unknown), pushed(1..=10).on("other")] {
        let team = first_reports(uncertain.clone()).reports("a", uncertain);
        assert_eq!(team.told(), []);
    }
}

#[test]
fn lines_that_line_up_again_are_new() {
    // `b` goes first either way, woken if it waited.
    for (uncertain, b) in [
        (pushed(Unknown), Resume),
        (pushed(1..=10).on("other"), Continue),
    ] {
        let team = first_reports(uncertain).pushes("a", 1..=10);
        assert_eq!(team.told(), [on("a", Yield, 1..=10), on("b", b, 1..=10)]);
    }
}

fn unknown_and_editing() -> Team {
    team().edits("a", Unknown).edits("b", Unknown)
}

#[test]
fn unknown_lines_order_no_one_until_a_branch_is_pushed() {
    assert_eq!(unknown_and_editing().told(), pair(Note));
}

#[test]
fn the_first_to_push_unknown_lines_goes_first_on_the_whole_file() {
    let team = unknown_and_editing().pushes("b", Unknown);
    assert_eq!(team.told(), [whole("a", Yield), whole("b", Continue)]);
    assert_eq!(team.sees("a"), [whole("a", Yield)]);
}

#[test]
fn a_waiter_for_the_whole_file_goes_on_once_it_is_free() {
    let team = unknown_and_editing().pushes("b", Unknown).leaves("b");
    assert_eq!(team.told(), [whole("a", Resume)]);
    assert_eq!(team.sees("a"), []);
}

const GENERATED: [&str; 3] = ["Cargo.lock", "nested/package-lock.json", "generated/api.rs"];

#[test]
fn generated_files_only_note() {
    for path in GENERATED {
        let team = team_on(path).pushes("a", 1..=10).pushes("b", 1..=10);
        assert_eq!(team.told(), pair(Note));
    }
}

#[test]
fn what_changes_in_a_generated_file_is_no_news() {
    for path in GENERATED {
        let both = team_on(path).pushes("a", 1..=10).pushes("b", 1..=10);
        let unknown = both.pushes("b", Unknown);
        assert_eq!(unknown.told(), []);
        assert_eq!(unknown.leaves("a").told(), []);
    }
}

#[test]
fn generated_files_only_note_across_bases_too() {
    for path in GENERATED {
        let other = work().and(path, 1..=10).on("other");
        let team = team_on(path).pushes("b", Unknown).reports("a", other);
        assert_eq!(team.told(), pair(Note));
    }
}

#[test]
fn only_paths_the_repository_generates_are_generated() {
    let ordinary = "generated/other.rs";
    let team = team_on(ordinary).pushes("a", 1..=10).pushes("b", 1..=10);
    let told = [on("a", Continue, 1..=10), on("b", Yield, 1..=10)];
    assert_eq!(team.told(), told);
}

/// `a` and `b` compete on `main`, and `c` is on another base.
fn across_bases() -> Team {
    let other = || pushed(1..=5).on("other");
    let two = team().pushes("a", 1..=5).pushes("b", 1..=5);
    two.reports("c", other()).reports("a", other())
}

#[test]
fn a_base_change_can_leave_one_group_and_join_another() {
    let told = [
        whole("a", Yield),
        on("a", Yield, 1..=5),
        whole("c", Yield),
        on("b", Resume, 1..=5),
    ];
    assert_eq!(across_bases().told(), told);
}

#[test]
fn those_on_one_base_keep_their_order_once_the_other_is_free() {
    let team = across_bases().leaves("b");
    let told = [on("a", Yield, 1..=5), on("c", Resume, 1..=5)];
    assert_eq!(team.told(), told);
    assert_eq!(team.leaves("c").told(), [on("a", Resume, 1..=5)]);
}

#[test]
fn leaving_one_file_keeps_the_order_in_another() {
    let on = |paths: &[&str]| WorkingSet {
        files: files(paths, 1..=5),
        ..pushed(1..=5)
    };
    let both = team().reports("a", on(&["one", FILE]));
    let one_left = both.reports("b", on(&["one", FILE])).pushes("a", 1..=5);
    let freed = one_left.heard_one("b");
    assert_eq!((freed.advice, freed.path.as_str()), (Resume, "one"));
    assert_eq!(one_left.lands("a").told(), [super::on("b", Resume, 1..=5)]);
}
