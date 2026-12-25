//! A deploy wakes a session by what it landed, which its client judges.
use super::*;

/// A deploy of a commit, as CI reports it.
fn rollout(status: &str, digit: char) -> Operation {
    let value = json!({"status": status, "environment": "production", "attempt": 1});
    set(KEY, value).at(digit)
}

fn on_branch(name: &str) -> WorkingSet {
    work().and("src/a", Unknown).branch(name)
}

/// `b`, whose branch landed, and `d` with work of its own both watch.
fn landed_and_watching() -> Board {
    let board = board().with("b", on_branch("Fix/Login"));
    let watched = board.watches("b", &[KEY]).watches("d", &[KEY]);
    watched.does("a", landed("fix/login", '2'))
}

/// What the session's client judges a deploy by, once Substate has said who
/// is at work on what.
fn judged(board: Board, name: &str) -> Option<Deploy> {
    let board = board.next(Store::reflect_sessions);
    let deployed = board.does("a", rollout("failed", '2'));
    deployed.notice(name, KEY).deploy
}

fn failed_with(landed: &[char]) -> Option<Deploy> {
    Some(Deploy {
        live: false,
        landed: landed.iter().copied().map(sha).collect(),
    })
}

#[test]
fn a_deploy_carries_what_the_session_landed_to_judge_it_by() {
    assert_eq!(judged(landed_and_watching(), "b"), failed_with(&['2']));
}

#[test]
fn a_deploy_says_when_the_session_has_work_still_to_land() {
    assert_eq!(judged(landed_and_watching(), "d"), failed_with(&[]));
}

#[test]
fn a_deploy_says_whether_it_is_live() {
    let deployed = landed_and_watching().does("a", rollout("deployed", '2'));
    assert!(deployed.notice("b", KEY).deploy.unwrap().live);
}

#[test]
fn a_session_that_moved_on_still_watches_its_landing_by_name() {
    let by_name = board().watches("c", &[KEY, "land/fix/login"]);
    let landed = by_name.does("a", landed("fix/login", '2'));
    assert_eq!(judged(landed, "c"), failed_with(&['2']));
}

#[test]
fn until_landings_are_reported_every_deploy_wakes() {
    assert_eq!(judged(board().watches("b", &[KEY]), "b"), None);
}

#[test]
fn a_session_without_work_or_watching_everything_hears_every_deploy() {
    let idle = landed_and_watching().with("e", work()).watches("e", &[KEY]);
    let everything = landed_and_watching().watches("d", &["**"]);
    assert_eq!([judged(idle, "e"), judged(everything, "d")], [None, None]);
}

#[test]
fn a_value_that_is_no_rollout_is_an_ordinary_key() {
    let word = landed_and_watching().sets("a", KEY, "deployed");
    assert_eq!(word.notice("b", KEY).deploy, None);
}

#[test]
fn a_session_that_ends_forgets_what_it_landed() {
    let landed = landed_and_watching();
    let ended = landed.clone().does("b", Operation::End);
    let kept = [landed, ended].map(|board| board.store.landed.contains_key(&id("b")));
    assert_eq!(kept, [true, false]);
}

/// `b` is on `fix`, whose first landing is deployed.
fn landed_once() -> Board {
    let landing = board()
        .with("b", on_branch("fix"))
        .does("a", landed("fix", '1'));
    landing.does("a", rollout("deployed", '1'))
}

fn wakes(board: &Board) -> bool {
    board.notice("b", KEY).kind == Kind::Changed
}

#[test]
fn a_deploy_from_before_the_newest_landing_waits_for_a_wake() {
    let newest = landed_once().watches("b", &[KEY]);
    let older = landed_once()
        .does("a", landed("fix", '2'))
        .watches("b", &[KEY]);
    assert_eq!((wakes(&newest), wakes(&older)), (true, false));
}

#[test]
fn a_deploy_since_the_newest_landing_wakes_whatever_it_carries() {
    let older = landed_once()
        .does("a", landed("fix", '2'))
        .watches("b", &[KEY]);
    // It may never carry the landing, if that didn't change the service.
    assert!(wakes(&older.does("a", rollout("deployed", '1'))));
}

/// `b` landed once, its next landing is queued, and it watches this too.
fn queued(watching: &str) -> Board {
    let queued = landed_once().sets("a", "land/fix", "queued");
    queued.watches("b", &[KEY, watching])
}

#[test]
fn a_deploy_waits_while_the_session_awaits_its_own_landing() {
    // Another's branch says nothing of when `b`'s work is out.
    for (watching, woken) in [("land/other", true), ("land/fix", false)] {
        let deployed = queued(watching).does("a", rollout("deployed", '1'));
        assert_eq!(wakes(&deployed), woken, "{watching}");
    }
}

#[test]
fn a_deploy_of_the_landing_awaited_wakes() {
    let landing = queued("land/fix").does("a", landed("fix", '2'));
    assert!(wakes(&landing.does("a", rollout("failed", '2'))));
}

#[test]
fn a_deploy_that_may_be_held_does_not_end_a_watch_once() {
    let landing = board().does("a", landed("other", '1'));
    let deployed = landing
        .does("b", watch(&[KEY]).once())
        .does("a", rollout("deployed", '2'));
    let next = deployed.reads("b").does("a", rollout("deployed", '3'));
    assert_eq!(next.told("b"), [KEY]);
}

fn hears_of_no_deploy(board: Board, watching: &[&str]) -> bool {
    let landing = board.watches("b", watching).does("a", landed("fix", '2'));
    landing.notice("b", "land/fix").no_deploy
}

#[test]
fn a_session_hears_with_its_landing_that_it_watches_no_deploy() {
    assert!(hears_of_no_deploy(
        landed_once(),
        &["land/fix", "checks/**"]
    ));
    assert!(!hears_of_no_deploy(
        landed_once(),
        &["land/fix", "deploy/*"]
    ));
}

#[test]
fn a_landing_where_no_deploy_is_reported_names_none_to_watch() {
    let bare = board().with("b", on_branch("fix"));
    assert!(!hears_of_no_deploy(bare, &["land/fix"]));
}
