//! What a watch covers, how long it lasts, and what it tells first.
use super::*;

#[test]
fn a_watch_of_one_name_covers_that_key_alone() {
    let watched = board().watches("b", &[KEY]).watches("e", &["deploy"]);
    let board = watched.sets("a", KEY, "ready");
    let told = ["b", "c", "e"].map(|name| board.told(name).len());
    assert_eq!(told, [1, 0, 0]);
}

#[test]
fn a_writer_is_not_told_of_its_own_change() {
    let both = || board().watches("a", &[KEY]).watches("b", &[KEY]);
    let told = |board: Board| ["a", "b"].map(|name| board.told(name).len());
    assert_eq!(told(both().sets("a", KEY, "ready")), [0, 1]);
    assert_eq!(told(both().sets("b", KEY, "done")), [1, 0]);
}

#[test]
fn changes_not_read_yet_are_told_as_the_last_one() {
    // What a session adds of its own stays out of the notice.
    let passed = set(KEY, "passed").explained("latest result", "https://example.test/1");
    let started = board().watches("b", &[KEY]).sets("a", KEY, "started");
    let board = started.does("a", passed);
    let notice = Notice {
        key: KEY.into(),
        status: "passed".into(),
        position: 3,
        kind: Kind::Changed,
        commit: None,
        told: vec![],
        messages: vec![],
        deploy: None,
        standing: false,
        no_deploy: false,
        detail: None,
        link: None,
    };
    assert_eq!(board.notices("b"), [notice]);
    assert_eq!(board.reads("b").told("b"), NOBODY);
}

#[test]
fn a_session_that_ended_is_told_nothing_more() {
    let ended = board().watches("d", &[KEY]).does("d", Operation::End);
    assert_eq!(ended.sets("a", KEY, "done").told("d"), NOBODY);
}

/// `b` watches everything deployed, after one deploy.
fn late_watcher() -> Board {
    let set = ready().sets("a", "deployed", "no");
    set.watches("b", &["deploy/**"])
}

#[test]
fn a_late_watcher_first_hears_what_a_key_holds() {
    assert_eq!(late_watcher().told("b"), [KEY]);
    assert_eq!(late_watcher().reads("b").told("b"), NOBODY);
}

#[test]
fn watching_the_same_again_repeats_nothing() {
    let again = late_watcher().reads("b").watches("b", &["deploy/**"]);
    assert_eq!(again.told("b"), NOBODY);
}

#[test]
fn a_writer_that_starts_to_watch_is_not_told_what_it_wrote() {
    let writer = late_watcher().watches("a", &["deploy/**"]);
    assert_eq!(writer.told("a"), NOBODY);
}

#[test]
fn a_pattern_covers_a_new_key_under_it_and_no_neighbour() {
    let read = late_watcher().reads("b");
    let board = read
        .sets("a", "deploy/api", "ready")
        .sets("a", "deployed", "yes");
    assert_eq!(board.told("b"), ["deploy/api"]);
}

#[test]
fn watching_another_name_keeps_the_first() {
    let both = late_watcher().reads("b").watches("b", &["release/**"]);
    let board = both
        .sets("a", "deploy/web", "failed")
        .sets("a", "release/web", "cut");
    assert_eq!(board.told("b"), ["deploy/web", "release/web"]);
}

/// `b` dropped one of the two names it watched, and one it never did.
fn dropped_one() -> Board {
    let two = board().watches("b", &["deploy/**", KEY]);
    two.does("b", unwatch(&["deploy/**", "build/**"]))
}

#[test]
fn unwatching_says_which_names_were_not_watched() {
    let answer = dropped_one().answer.remove(0);
    let not_watched = ("build/**", substate_protocol::keys::NOT_WATCHED);
    assert_eq!((answer.key.as_str(), answer.status.as_str()), not_watched);
    assert_eq!(dropped_one().answer.len(), 1);
}

#[test]
fn unwatching_drops_exactly_the_names_given() {
    let board = dropped_one().sets("a", "deploy/api", "ready");
    assert_eq!(board.sets("a", KEY, "ready").told("b"), [KEY]);
}

#[test]
fn unwatching_the_last_name_leaves_no_watch() {
    let none = dropped_one().does("b", unwatch(&[KEY]));
    assert_eq!((none.answer.len(), none.store.subscriptions.len()), (0, 0));
    assert_eq!(none.sets("a", KEY, "failed").told("b"), NOBODY);
}

#[test]
fn a_watch_dropped_before_it_told_what_a_key_holds_tells_nothing() {
    let dropped = ready().watches("c", &[KEY]).does("c", unwatch(&[KEY]));
    assert_eq!(dropped.told("c"), NOBODY);
}

#[test]
fn unwatching_nothing_is_refused() {
    let reason = board().refuses("b", unwatch(&[]));
    assert_eq!(reason, "name a key to stop watching");
}

fn watching_once(board: Board, key: &str) -> Board {
    board.does("b", watch(&[key]).once())
}

#[test]
fn a_watch_once_outlasts_what_the_key_already_holds() {
    let told = watching_once(ready(), KEY);
    assert_eq!(told.told("b"), [KEY]);
    assert_eq!(told.reads("b").sets("a", KEY, "deployed").told("b"), [KEY]);
}

#[test]
fn a_watch_once_ends_with_the_first_change() {
    let changed = watching_once(board(), KEY).sets("a", KEY, "deployed");
    let next = changed.reads("b").sets("a", KEY, "deploying");
    assert_eq!((next.told("b").len(), next.store.once.len()), (0, 0));
}

/// `b` watched the key once, and it changed twice before `b` read.
fn changed_twice() -> Board {
    let changed = watching_once(board(), KEY).sets("a", KEY, "deploying");
    changed.sets("a", KEY, "deployed")
}

#[test]
fn a_watch_once_tells_of_a_key_that_changed_again_before_it_was_read() {
    let notice = changed_twice().notice("b", KEY);
    let told = (notice.kind, notice.status.as_str(), notice.standing);
    assert_eq!(told, (Kind::Changed, "deployed", false));
}

#[test]
fn a_key_that_changed_twice_is_told_once() {
    let read = changed_twice().reads("b");
    assert_eq!(read.told("b"), NOBODY);
    assert_eq!(read.sets("a", KEY, "failed").told("b"), NOBODY);
}

#[test]
fn a_change_as_the_watch_ends_is_told_though_the_key_changes_again() {
    let told = board().watches("b", &[KEY]).sets("a", KEY, "queued");
    let since = told.reads("b").sets("a", KEY, "deploying");
    let ended = since.does("b", rewatch(&[], &[KEY]));
    let notice = ended.sets("a", KEY, "deployed").notice("b", KEY);
    assert_eq!(notice.status, "deployed");
}

#[test]
fn a_key_watched_again_is_told_as_it_is_though_an_older_change_was_read() {
    let once = watching_once(board(), KEY).sets("a", KEY, "deploying");
    let missed = once.reads("b").sets("a", KEY, "deployed");
    let again = watching_once(missed, KEY);
    assert_eq!(again.notice("b", KEY).status, "deployed");
}

#[test]
fn ones_own_write_leaves_nothing_to_tell() {
    let own = changed_twice().sets("b", KEY, "mine");
    assert_eq!(own.told("b"), NOBODY);
}

#[test]
fn dropping_another_watch_keeps_what_a_watch_once_had_to_tell() {
    let both = changed_twice().watches("b", &["build/web"]);
    let dropped = both.does("b", unwatch(&["build/web"]));
    assert_eq!(dropped.told("b"), [KEY]);
}

#[test]
fn a_watch_once_outlasts_the_sessions_own_write() {
    let own = watching_once(board(), KEY).sets("b", KEY, "mine");
    assert_eq!(own.sets("a", KEY, "theirs").told("b"), [KEY]);
}

#[test]
fn a_plain_watch_after_a_watch_once_keeps_the_name() {
    let plain = watching_once(board(), "release/**").watches("b", &["release/**"]);
    let changed = plain.sets("a", "release/web", "cut").reads("b");
    let next = changed.sets("a", "release/api", "cut");
    assert!(next.store.once.is_empty());
    assert_eq!(next.told("b"), ["release/api"]);
}

#[test]
fn unwatching_a_name_watched_once_forgets_it_was() {
    let dropped = watching_once(board(), "build/**").does("b", unwatch(&["build/**"]));
    assert!(dropped.store.once.is_empty());
}

const UNIT: &str = "checks/unit";

/// `b` watches three names, and has been told of a check.
fn told_of_a_check() -> Board {
    let watched = board().watches("b", &[KEY, "checks/**", "release/web"]);
    watched.sets("a", UNIT, "running").reads("b")
}

#[test]
fn until_a_client_says_what_it_told_no_change_is_missed() {
    let changed = told_of_a_check().sets("a", UNIT, "passed");
    assert_eq!(changed.told("b"), [UNIT]);
}

#[test]
fn a_heard_key_ends_the_pattern_that_covered_it_and_no_other() {
    let heard = told_of_a_check().does("b", rewatch(&[], &[UNIT]));
    let changed = heard.sets("a", UNIT, "failed").sets("a", KEY, "ready");
    assert_eq!(changed.told("b"), [KEY]);
}

/// `b` heard of the key, and watches this next.
fn heard_then(keys: &[&str]) -> Board {
    let heard = board().watches("b", &[KEY]).sets("a", KEY, "failed");
    heard.reads("b").does("b", rewatch(keys, &[KEY]))
}

#[test]
fn a_heard_key_named_again_waits_for_the_next_change() {
    let again = heard_then(&[KEY]);
    assert_eq!(again.told("b"), NOBODY);
    assert_eq!(again.sets("a", KEY, "ready").told("b"), [KEY]);
}

#[test]
fn naming_a_heard_key_another_way_repeats_nothing() {
    assert_eq!(heard_then(&["deploy/*"]).told("b"), NOBODY);
}

#[test]
fn a_change_told_while_the_client_rearms_is_not_lost() {
    let changed = board().watches("b", &[KEY]).sets("a", KEY, "ready");
    let rearmed = changed.does("b", rewatch(&[KEY], &[KEY]));
    assert_eq!(rearmed.told("b"), [KEY]);
}

#[test]
fn hearing_the_last_name_leaves_no_watch_and_then_changes_nothing() {
    let none = heard_then(&[]);
    let again = none.clone().does("b", rewatch(&[], &[KEY]));
    assert!(none.store.subscriptions.is_empty());
    assert_eq!(again.store.position(), none.store.position());
}

#[test]
fn a_change_never_told_is_said_when_the_session_watches_again() {
    let heard = told_of_a_check().does("b", rewatch(&[], &[UNIT]));
    let missed = heard.sets("a", UNIT, "failed").reads("b");
    assert_eq!(
        missed.does("b", rewatch(&["checks/*"], &[])).told("b"),
        [UNIT]
    );
}

/// Two keys are set, and `b` has read one of them.
fn watching_after_a_read() -> Board {
    let set = ready().sets("a", UNIT, "passed");
    set.does("b", watch(&[KEY, "checks/*"]).having_read(KEY, 1))
}

#[test]
fn a_first_watch_says_what_a_key_holds_unless_the_session_read_it() {
    let board = watching_after_a_read();
    assert_eq!(board.told("b"), [UNIT]);
    assert!(board.notice("b", UNIT).standing);
}

#[test]
fn the_next_change_of_a_key_that_was_read_is_news() {
    let changed = watching_after_a_read().reads("b").sets("a", KEY, "failed");
    assert_eq!(changed.told("b"), [KEY]);
    assert!(!changed.notice("b", KEY).standing);
}

#[test]
fn a_change_between_the_read_and_the_watch_is_told() {
    let changed = ready().sets("a", KEY, "failed");
    let watching = changed.does("b", watch(&[KEY]).having_read(KEY, 1));
    assert_eq!(watching.told("b"), [KEY]);
}

/// A landing that `b` watched before it started and `c` since, each way.
fn landing_under_way() -> [Board; 2] {
    let ways = [
        ("running", watch(&["land/fix"])),
        ("try-running", watch(&["land/fix"]).once()),
    ];
    ways.map(|(under_way, op)| {
        let running = board()
            .does("b", op.clone())
            .sets("a", "land/fix", under_way);
        running.does("c", op)
    })
}

#[test]
fn a_landing_under_way_wakes_no_one() {
    for running in landing_under_way() {
        assert_eq!([running.told("b"), running.told("c")], [NOBODY; 2]);
    }
}

#[test]
fn a_landing_that_ends_wakes_all_who_watch_it() {
    for running in landing_under_way() {
        let ended = running.does("a", landed("fix", '1'));
        assert_eq!([ended.told("b"), ended.told("c")], [["land/fix"]; 2]);
    }
}

#[test]
fn any_other_key_under_way_is_a_change_like_the_rest() {
    let watched = board().watches("b", &["test/login"]);
    let running = watched.sets("a", "test/login", "running");
    assert_eq!(running.told("b"), ["test/login"]);
}
