//! What advice says beyond who goes first: whether it wakes, and whose
//! branch to build on.
use super::*;
use substate_protocol::{BuildOn, WorkingSet};
use substate_testkit::{Work, editing, files, pushed, work};

/// The advice that isn't a repeat: what, where, and whether it waits for
/// the session's next wake.
fn fresh(team: &Team, name: &str) -> Vec<(Advice, String, bool)> {
    let told = team.heard(name).into_iter().filter(|signal| !signal.repeat);
    told.map(|s| (s.advice, s.path, s.waiting)).collect()
}

/// `b`, still editing, meets `a` in one file and then `c` in another too.
fn waiting_for_two() -> Team {
    let two = team().reports("a", branch("a", &["p.rs"]));
    let two = two.reports("c", branch("c", &["q.rs"]));
    two.reports("b", in_files(&["p.rs"]))
        .reports("b", in_files(&["p.rs", "q.rs"]))
}

fn in_files(paths: &[&str]) -> WorkingSet {
    WorkingSet {
        files: files(paths, 1..=5),
        ..work()
    }
}

fn branch(name: &str, paths: &[&str]) -> WorkingSet {
    WorkingSet {
        pushed: true,
        ..in_files(paths).branch(&format!("{name}/work"))
    }
}

#[test]
fn a_session_told_to_wait_for_the_first_time_wakes() {
    let ahead = team().reports("a", branch("a", &["p.rs"]));
    let team = ahead.reports("b", in_files(&["p.rs"]));
    assert_eq!(fresh(&team, "b"), [(Yield, "p.rs".into(), false)]);
}

#[test]
fn a_session_already_waiting_hears_more_waiting_with_its_next_wake() {
    let more = [(Yield, "q.rs".into(), true)];
    assert_eq!(fresh(&waiting_for_two(), "b"), more);
}

#[test]
fn a_session_wakes_once_nothing_holds_it() {
    let still_held = waiting_for_two().leaves("a");
    let free = still_held.clone().leaves("c");
    assert_eq!(fresh(&still_held, "b"), [(Resume, "p.rs".into(), true)]);
    assert_eq!(fresh(&free, "b"), [(Resume, "q.rs".into(), false)]);
}

#[test]
fn of_several_pushed_branches_ahead_advice_names_the_one_holding_the_rest() {
    let on_d = [BuildOn::Other("d/work".into()), BuildOn::This];
    for (d_holds, build_on) in [("dc", on_d), ("d", [const { BuildOn::Neither }; 2])] {
        let c = team().reports("c", branch("c", &["p.rs"]).holding("c"));
        let both = c.reports("d", branch("d", &["q.rs"]).holding(d_holds));
        let told = both.reports("b", in_files(&["p.rs", "q.rs"])).heard("b");
        let told = told.into_iter().map(|s| (s.branch.unwrap(), s.build_on));
        let ahead = ["c/work", "d/work"].map(String::from).into_iter();
        let expected: Vec<_> = ahead.zip(build_on.map(Some)).collect();
        assert_eq!(told.collect::<Vec<_>>(), expected);
    }
}

#[test]
fn a_yield_names_the_leader_as_its_session_key_does() {
    let team = team().reports("first", pushed(1..=5).named("Expiry"));
    let team = team.pushes("second", 1..=5);
    let other = |name: &str| team.heard_one(name).other;
    assert_eq!(
        (other("second"), other("first")),
        (Some("expiry".into()), None)
    );
    assert_eq!(team.standing("second")[0].other.as_deref(), Some("expiry"));
}

#[test]
fn a_leader_without_a_name_stays_unnamed() {
    let named = team().reports("first", pushed(1..=5).named("Expiry"));
    // The name left with its session.
    let unnamed = named.pushes("second", 1..=5).leaves("first");
    let team = unnamed.reports("third", pushed(1..=5).named("late"));
    assert_eq!(team.heard_one("third").other, None);
    assert_eq!(team.heard_one("second").other, None);
}

/// `b` waits for a branch that has a name.
fn behind_drafts() -> Team {
    let drafts = pushed(1..=20).branch("alice/drafts").named("alice-drafts");
    team().reports("a", drafts).pushes("b", 2..=3)
}

#[test]
fn a_yield_names_the_leaders_branch() {
    let told = behind_drafts().heard_one("b");
    assert_eq!(told.branch.as_deref(), Some("alice/drafts"));
    assert_eq!(
        (told.other.as_deref(), told.repeat),
        (Some("alice-drafts"), false)
    );
}

#[test]
fn more_lines_behind_the_same_leader_do_not_wake_again() {
    let told = behind_drafts().pushes("b", [2..=3, 10..=12]).heard("b");
    let repeats: Vec<_> = told.iter().map(|s| (s.advice, s.repeat)).collect();
    assert_eq!(repeats, [(Yield, true)]);
}

#[test]
fn waiting_again_after_both_left_wakes_again() {
    let apart = behind_drafts().lands("a").lands("b");
    let team = apart.pushes("a", 1..=20).pushes("b", 2..=4);
    assert!(!team.heard_one("b").repeat);
}

/// `revisions` holds `drafts`' commit and changes the file on top of it.
fn built_on_drafts() -> Team {
    let drafts = team().reports("drafts", pushed(1..=9).committed('a').holding("a"));
    drafts.reports("revisions", pushed(1..=9).committed('b').holding("ba"))
}

/// `drafts` was rebased and pushed again, after `revisions` pushed.
fn drafts_changed() -> Team {
    built_on_drafts().reports("drafts", pushed(1..=9).committed('c').holding("c"))
}

fn waiting(team: &Team) -> Vec<Event> {
    let mut told = team.told();
    told.retain(|(_, advice, _)| *advice == Yield);
    told
}

#[test]
fn a_branch_never_waits_for_the_one_it_is_built_on() {
    let rebased = pushed(1..=9).committed('d').holding("dc");
    let again = drafts_changed().reports("revisions", rebased);
    assert_eq!(
        (waiting(&built_on_drafts()), waiting(&again)),
        (vec![], vec![])
    );
}

#[test]
fn a_branch_built_on_another_rebases_onto_it_when_it_changes() {
    let team = drafts_changed();
    let signal = team.heard_one("revisions");
    assert_eq!(waiting(&team), [on("revisions", Yield, 1..=9)]);
    assert!(signal.rebase && !signal.repeat, "{signal:?}");
}

/// Two sessions in one checkout, each of which reports every edit there.
fn one_checkout(holding: &str, pushed: bool) -> [WorkingSet; 2] {
    let work = editing(1..=6).checkout('c').holding(holding);
    [
        WorkingSet {
            pushed,
            ..work.clone()
        },
        WorkingSet { pushed, ..work },
    ]
}

#[test]
fn sessions_in_one_checkout_never_wait_for_each_other() {
    let mut team = team();
    // Editing, committing, pushing, amending and editing on.
    for (holding, pushed) in [
        ("", false),
        ("1", false),
        ("1", true),
        ("2", false),
        ("2", true),
        ("2", false),
    ] {
        for (name, work) in ["a", "b"].into_iter().zip(one_checkout(holding, pushed)) {
            team = team.reports(name, work);
            assert_eq!(team.told(), []);
        }
    }
}

/// Two sessions share a checkout, behind `z` in another.
fn one_checkout_behind_another() -> Team {
    let [a, b] = one_checkout("2", false);
    let two = team().reports("a", a).reports("b", b);
    two.reports("z", pushed(1..=6).checkout('d').holding("3"))
}

#[test]
fn sessions_in_one_checkout_both_wait_for_another() {
    let both = [on("a", Yield, 1..=6), on("b", Yield, 1..=6)];
    assert_eq!(waiting(&one_checkout_behind_another()), both);
}

#[test]
fn sessions_in_one_checkout_both_go_on_once_another_leaves() {
    let both = [on("a", Resume, 1..=6), on("b", Resume, 1..=6)];
    assert_eq!(one_checkout_behind_another().leaves("z").told(), both);
}
