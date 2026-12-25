//! Sessions holding the same commit hold the same change, so it is no
//! conflict between them. Each still competes with everyone else's.
use super::whole_file::file_order;
use super::*;
use substate_protocol::WorkingSet;
use substate_testkit::{FILE, Unknown, Work, files, lines, pushed, work};

const X: char = '1';
const Y: char = '2';

#[test]
fn copies_are_silent_whatever_their_lines() {
    for span in [Some(vec![lines(1..=3)]), Some(vec![lines(7..=9)]), None] {
        for file in [FILE, "Cargo.lock"] {
            let team = team_on(file).commits("a", X, 1..=3);
            let team = team.commits("b", X, span.clone());
            let heard = (team.told(), team.sees("a"), team.sees("b"));
            assert_eq!(heard, Default::default());
        }
    }
}

/// `b` has a copy of `a`'s commit, on another base.
fn copied_across_bases(file: &'static str) -> Team {
    let copy = work().and(file, 1..=3).committed(X).on("other");
    let team = team_on(file).commits("a", X, 1..=3);
    team.reports(
        "b",
        WorkingSet {
            pushed: true,
            ..copy
        },
    )
}

/// Until it commits something else there.
fn diverged(file: &'static str) -> Team {
    let own = work().and(file, 1..=3).committed(Y).on("other");
    copied_across_bases(file).reports(
        "b",
        WorkingSet {
            pushed: true,
            ..own
        },
    )
}

#[test]
fn copies_are_silent_across_bases() {
    for file in [FILE, "Cargo.lock"] {
        assert_eq!(copied_across_bases(file).told(), []);
    }
}

#[test]
fn a_copy_changed_since_competes() {
    for (file, met) in [(FILE, file_order()), ("Cargo.lock", pair(Note))] {
        let team = diverged(file);
        assert_eq!(team.told(), met);
        assert_eq!(team.sees("a"), met[..1]);
    }
}

#[test]
fn a_waiter_that_is_a_copy_again_goes_on() {
    for (file, told) in [(FILE, vec![whole("b", Resume)]), ("Cargo.lock", vec![])] {
        let team = diverged(file).commits("b", X, Unknown);
        assert_eq!((team.told(), team.sees("a")), (told, vec![]));
    }
}

fn two_copies() -> Team {
    team().commits("a", X, 5..=7).commits("b", X, 5..=7)
}

fn conflict() -> [Event; 2] {
    [on("a", Continue, 5..=7), on("b", Yield, 5..=7)]
}

#[test]
fn an_uncommitted_edit_to_a_copy_competes_once() {
    let edited = two_copies().pushes("b", 5..=7);
    assert_eq!(edited.told(), conflict());
    assert_eq!(edited.pushes("b", 5..=7).told(), []);
}

#[test]
fn undoing_an_edit_to_a_copy_frees_its_waiter() {
    let undone = two_copies().pushes("b", 5..=7).commits("b", X, 5..=7);
    assert_eq!(undone.told(), [on("b", Resume, 5..=7)]);
    assert_eq!(undone.sees("b"), []);
}

#[test]
fn the_first_to_report_stays_first_when_it_is_the_one_to_edit() {
    assert_eq!(two_copies().pushes("a", 5..=7).told(), conflict());
}

#[test]
fn committing_the_edit_to_a_copy_keeps_the_dispute() {
    let committed = two_copies().pushes("a", 5..=7).commits("a", Y, 5..=7);
    assert_eq!(committed.told(), []);
    assert_eq!(committed.sees("b"), [on("b", Yield, 5..=7)]);
}

#[test]
fn a_leader_that_is_a_copy_again_frees_its_waiter() {
    let committed = two_copies().pushes("a", 5..=7).commits("a", Y, 5..=7);
    let undone = committed.commits("a", X, 5..=7);
    assert_eq!(undone.told(), [on("b", Resume, 5..=7)]);
    assert_eq!(undone.leaves("a").told(), []);
}

/// Two copies whose lines are unknown, and `c` with work of its own.
fn unknown_copies() -> Team {
    let copies = team().commits("a", X, Unknown).commits("b", X, Unknown);
    copies.pushes("c", Unknown)
}

#[test]
fn copies_of_unknown_lines_never_hide_an_independent_order() {
    let team = unknown_copies();
    let told = [
        whole("a", Continue),
        whole("b", Continue),
        whole("c", Yield),
    ];
    assert_eq!(team.told(), told);
    assert_eq!(team.sees("b"), told[1..2]);
}

#[test]
fn copies_have_no_order_left_once_the_other_leaves() {
    let team = unknown_copies().leaves("c");
    assert_eq!((team.told(), team.sees("a")), (vec![], vec![]));
}

#[test]
fn copies_of_unknown_lines_compete_once_one_is_edited() {
    let edited = unknown_copies().leaves("c").pushes("b", Unknown);
    assert_eq!(edited.told(), file_order());
}

#[test]
fn a_second_edited_copy_of_unknown_lines_changes_no_ones_place() {
    let edited = unknown_copies().leaves("c").pushes("b", Unknown);
    let both = edited.pushes("a", Unknown);
    assert_eq!(
        (both.told(), both.sees("b")),
        (vec![], vec![whole("b", Yield)])
    );
}

/// `z` is ahead of two copies of another commit.
fn behind_independent_work() -> Team {
    let two = team().commits("z", Y, 1..=4).commits("a", X, 1..=4);
    two.commits("b", X, 1..=4)
}

#[test]
fn each_copy_waits_for_independent_work_ahead_of_it() {
    let team = behind_independent_work();
    assert_eq!(team.told(), [on("b", Yield, 1..=4)]);
    assert_eq!(team.sees("z"), [on("z", Continue, 1..=4)]);
}

#[test]
fn independent_work_leaving_frees_every_copy() {
    let team = behind_independent_work().leaves("z");
    let told = [on("a", Resume, 1..=4), on("b", Resume, 1..=4)];
    let views = ["z", "a", "b"].map(|name| team.sees(name));
    assert_eq!(team.told(), told);
    assert_eq!(views, [const { Vec::new() }; 3]);
}

/// `c` waits for two copies that cover different lines.
fn ahead_of_later_work() -> Team {
    let copies = team().commits("a", X, 1..=6).commits("b", X, 3..=8);
    copies.pushes("c", 1..=8)
}

#[test]
fn two_copies_each_compete_with_later_work() {
    let team = ahead_of_later_work();
    let told = [
        on("a", Continue, 1..=6),
        on("b", Continue, 3..=8),
        on("c", Yield, 1..=6),
        on("c", Yield, 7..=8),
    ];
    assert_eq!(team.told(), told);
    assert_eq!(
        (team.sees("b"), team.sees("c")),
        (told[1..2].into(), told[2..].into())
    );
}

#[test]
fn a_copy_leaving_frees_only_the_lines_no_other_copy_holds() {
    let team = ahead_of_later_work().leaves("a");
    let told = [on("c", Resume, 1..=2), on("c", Yield, 3..=6)];
    assert_eq!(team.told(), told);
    assert_eq!(team.sees("c"), [on("c", Yield, 3..=8)]);
    assert_eq!(team.leaves("b").told(), [on("c", Resume, 3..=8)]);
}

/// `c` has a copy of `a`'s commit, and `b`'s work came between.
fn a_later_copy() -> Team {
    let two = team().commits("a", X, 1..=5).commits("b", Y, 1..=5);
    two.commits("c", X, 1..=5)
}

#[test]
fn a_later_copy_waits_only_for_earlier_independent_work() {
    let team = a_later_copy();
    let views = ["a", "b", "c"].map(|name| team.sees(name).remove(0).1);
    assert_eq!(team.told(), [on("c", Yield, 1..=5)]);
    assert_eq!(views, [Continue, Yield, Yield]);
}

#[test]
fn a_later_copy_goes_on_once_the_work_between_leaves() {
    let team = a_later_copy().leaves("b");
    assert_eq!(team.told(), [on("c", Resume, 1..=5)]);
    assert_eq!((team.sees("a"), team.sees("c")), (vec![], vec![]));
}

#[test]
fn a_commit_is_shared_only_on_the_paths_it_is_named_for() {
    let paths = ["different", "dirty", "shared"];
    let mut b = WorkingSet {
        files: files(&paths, 1..=5),
        ..pushed(1..=5)
    };
    let a = b.clone().committed(X);
    b.origins = [("shared", X), ("different", Y)]
        .map(|(path, digit)| (path.into(), substate_testkit::sha(digit)))
        .into();
    let team = team().reports("a", a).reports("b", b);
    for (name, advice) in [("a", Continue), ("b", Yield)] {
        for told in [team.heard(name), team.standing(name)] {
            let told = told.iter().map(|s| (s.path.as_str(), s.advice));
            let apart = [("different", advice), ("dirty", advice)];
            assert_eq!(told.collect::<Vec<_>>(), apart);
        }
    }
}

/// Two copies on lines apart, both ahead of `c`, and `a` edits its own.
fn copies_apart() -> Team {
    let copies = team().commits("a", X, 1..=2).commits("b", X, 4..=5);
    copies.pushes("c", 1..=5).pushes("a", 1..=2)
}

#[test]
fn an_edited_copy_notes_the_other_and_reorders_no_one() {
    let team = copies_apart();
    let c = [on("c", Yield, 1..=2), on("c", Yield, 4..=5)];
    let a = [whole("a", Note), on("a", Continue, 1..=2)];
    assert_eq!(team.told(), pair(Note));
    assert_eq!((team.sees("c"), team.sees("a")), (c.into(), a.into()));
}

#[test]
fn a_copy_again_drops_the_note_and_keeps_its_place() {
    let undone = copies_apart().commits("a", X, 1..=2);
    assert_eq!(undone.told(), []);
    assert_eq!(undone.sees("a"), [on("a", Continue, 1..=2)]);
}

#[test]
fn a_copy_leaving_keeps_others_waiting_for_the_rest() {
    let team = copies_apart().leaves("a");
    assert_eq!(team.told(), [on("c", Resume, 1..=2)]);
    assert_eq!(team.sees("c"), [on("c", Yield, 4..=5)]);
}

/// `b` waited for `a` with `c`'s commit, and now has `a`'s.
fn moved_between_groups() -> Team {
    let three = team().commits("a", X, 1..=8).commits("b", Y, 1..=8);
    three.commits("c", Y, 1..=8).commits("b", X, 1..=8)
}

#[test]
fn a_waiter_that_takes_the_commit_ahead_goes_on() {
    let team = moved_between_groups();
    let views = ["a", "b", "c"].map(|name| team.sees(name).remove(0).1);
    assert_eq!(team.told(), [on("b", Resume, 1..=8)]);
    assert_eq!(views, [Continue, Continue, Yield]);
}

#[test]
fn no_one_competes_once_all_hold_one_commit() {
    let team = moved_between_groups().commits("c", X, 1..=8);
    let views = ["a", "b", "c"].map(|name| team.sees(name));
    assert_eq!(team.told(), [on("c", Resume, 1..=8)]);
    assert_eq!(views, [const { Vec::new() }; 3]);
}
