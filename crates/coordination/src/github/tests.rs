//! What a repository's pushes, checks and reviews come to, and who is told.
use super::*;
use Status::*;
use substate_protocol::Lines;
use substate_protocol::github::{Kind, Pull, Verdict};
use substate_protocol::keys::Json;
use substate_testkit::github::{check, fact, named_check, pull, push, review};
use substate_testkit::{Work, id, lines, work};

const HEAD: &str = "substate/heads/trunk";
const HEALTH: &str = "substate/health/trunk";

/// A repository and the sessions at work in it. Each step gives the
/// repository after it, saved and read back.
#[derive(Default)]
struct Repo {
    state: State,
    active: Active,
    step: u64,
    /// What the last step told.
    told: Deliveries,
}

fn repo() -> Repo {
    Repo::default()
}

impl Repo {
    fn with(mut self, name: &str, work: WorkingSet) -> Self {
        self.active.insert(id(name), work);
        self
    }

    fn hears(mut self, fact: &Fact) -> Self {
        self.step += 1;
        self.told = self.state.apply(fact, self.step, &self.active);
        let rows = self.state.rows().unwrap();
        self.state = State::from_rows(&rows).unwrap();
        assert_eq!(self.state.rows().unwrap(), rows);
        self
    }

    fn pushed(self, branch: &str, before: &str, head: &str) -> Self {
        self.hears(&push(branch, before, head, &[]))
    }

    fn checked(self, branch: &str, head: &str, status: Status, at: u64) -> Self {
        self.hears(&check(branch, head, status, at))
    }

    fn told(&self) -> Vec<(&str, Kind)> {
        let told = self.told.iter();
        told.map(|(to, notice)| (to.0.as_str(), notice.kind))
            .collect()
    }

    fn record(&self, key: &str) -> Record {
        let key = Some(key.into());
        let mut records = self.state.operate(Operation::State { key });
        assert_eq!(records.len(), 1);
        records.remove(0)
    }

    fn head(&self) -> String {
        self.record(HEAD).head
    }

    /// A branch's health key: its value, and the branch and head a result
    /// is about, which wakes the one session there.
    fn health(&self, branch: &str) -> (Json, Option<About>) {
        let key = self.state.health_keys().remove(branch).unwrap();
        (key.value, key.about)
    }

    /// The default branch's pushes, newest first, as the dashboard shows them.
    fn pushes(&self) -> Vec<(Record, Option<u64>)> {
        self.state.default_pushes(10)
    }
}

/// A result of this kind for a branch at a commit.
fn result(word: &str, branch: &str, head: &str) -> (Json, Option<About>) {
    (word.into(), Some(About::Head(branch.into(), head.into())))
}

fn unknown() -> (Json, Option<About>) {
    ("unknown".into(), None)
}

fn on(branch: &str, head: &str, base: &str) -> WorkingSet {
    work().at(branch, head).on(base)
}

/// Lands a change of lines 2–6 in each of these.
fn landing() -> Fact {
    push("trunk", "base", "new", &["code", "Cargo.lock"])
}

/// What a session with this work is told of the landing.
fn told_of_landing(work: WorkingSet) -> Vec<(Kind, u64, Option<String>, Option<Lines>)> {
    let told = repo().with("a", work).hears(&landing()).told.into_iter();
    told.map(|(_, n)| (n.kind, n.position, n.path, n.lines))
        .collect()
}

#[test]
fn a_landing_wakes_those_who_changed_its_lines() {
    let local = on("topic", "other", "base").and("code", [1..=2, 4..=8]);
    // The landing ends first in the second, which then names a line more, as a report does.
    let told =
        [2..=2, 4..=7].map(|shared| (Kind::Landed, 1, Some("code".into()), Some(lines(shared))));
    assert_eq!(told_of_landing(local), told);
}

#[test]
fn a_landing_wakes_no_one_for_a_shared_path_alone() {
    let topic = || on("topic", "other", "base");
    let mut fork = topic().and("code", 2..=6);
    fork.git.as_mut().unwrap().slug = "fork/repo".into();
    for quiet in [
        topic().and("code", 7..=9),
        topic().and("code", substate_testkit::Unknown),
        topic().and("Cargo.lock", 2..=6),
        topic().and("elsewhere", 2..=6),
        on("topic", "other", "older").and("code", 2..=6),
        fork,
    ] {
        assert_eq!(told_of_landing(quiet), []);
    }
}

#[test]
fn a_landing_never_wakes_who_pushed_it() {
    let own = on("trunk", "new", "base").and("code", 2..=6);
    assert_eq!(told_of_landing(own), []);
}

#[test]
fn a_push_delivered_twice_counts_once() {
    let local = on("topic", "other", "base").and("code", 2..=6);
    let twice = repo().with("a", local).hears(&landing()).hears(&landing());
    assert_eq!(twice.told(), []);
    assert_eq!(twice.record(HEAD).position, 1);
}

#[test]
fn a_push_is_pending_and_its_branch_unknown_until_a_check_reports() {
    let pushed = repo().pushed("trunk", "base", "new");
    assert_eq!(pushed.record("push/new").status, Pending);
    assert_eq!(pushed.record(HEALTH).status, Unknown);
    assert_eq!(pushed.health("trunk"), unknown());
}

/// A session is at the feature's head, and another names the same commit on
/// a branch of its own.
fn feature() -> Repo {
    let two = repo()
        .with("target", work().at("feature", "x"))
        .with("branch", work().at("other", "x"));
    two.pushed("feature", "base", "x")
}

#[test]
fn a_feature_result_is_about_its_head_and_tells_no_one_else() {
    let failed = feature().checked("feature", "x", Failed, 1000);
    assert_eq!(failed.told(), []);
    assert_eq!(failed.health("feature"), result("red", "feature", "x"));
    assert_eq!(failed.record("push/x").position, 2);
}

#[test]
fn only_a_newer_result_replaces_one() {
    for (at, word) in [(999, "red"), (1001, "green")] {
        let failed = feature().checked("feature", "x", Failed, 1000);
        let passed = failed.checked("feature", "x", Passed, at);
        assert_eq!(passed.health("feature"), result(word, "feature", "x"));
    }
}

#[test]
fn a_branch_name_too_long_or_folded_onto_another_gets_no_keys() {
    let long = format!("{}/{}", "a".repeat(90), "b".repeat(90));
    let branches = [("Topic", "1"), ("topic", "2"), (&long, "3"), ("trunk", "4")].into_iter();
    let repo = branches.fold(repo(), |repo, (branch, head)| {
        repo.pushed(branch, "base", head)
    });
    // Head and health keys are named alike: the first of two names that
    // fold together keeps the key.
    for keys in [repo.state.head_keys(), repo.state.health_keys()] {
        assert_eq!(keys.keys().collect::<Vec<_>>(), ["topic", "trunk"]);
        assert_eq!(keys["topic"].commit.as_deref(), Some("1"));
    }
}

/// Commit `b` failed before the push of it came. A session is on it.
fn early_failure() -> Repo {
    let repo = repo().with("target", work().at("trunk", "b"));
    repo.pushed("trunk", "base", "a")
        .checked("trunk", "b", Failed, 12)
}

#[test]
fn a_check_ahead_of_its_push_cannot_advance_the_head() {
    let early = early_failure();
    assert_eq!(
        (early.told(), early.record(HEALTH).head),
        (vec![], "a".into())
    );
}

#[test]
fn an_early_failure_is_red_as_soon_as_its_head_arrives() {
    let arrived = early_failure().pushed("trunk", "a", "b");
    // The session on it hears its health key, and no one is built on it.
    assert_eq!(arrived.told(), []);
    assert_eq!(arrived.health("trunk"), result("red", "trunk", "b"));
}

#[test]
fn a_late_push_and_its_check_cannot_rewind_the_head() {
    let arrived = early_failure().pushed("trunk", "a", "b");
    let late = arrived
        .pushed("trunk", "base", "a")
        .checked("trunk", "a", Passed, 999);
    let health = late.record(HEALTH);
    assert_eq!((health.head.as_str(), health.status), ("b", Red));
    assert_eq!(late.record("push/a").status, Passed);
}

#[test]
fn a_new_head_starts_unknown() {
    let next = early_failure()
        .pushed("trunk", "a", "b")
        .pushed("trunk", "b", "c");
    assert_eq!(next.record(HEALTH).status, Unknown);
}

#[test]
fn green_requires_all_named_checks_and_conflicting_timestamps_are_uncertain() {
    let mut repo = repo().pushed("trunk", "base", "a");
    for (name, status, time, expected) in [
        ("lint", Pending, 50, Unknown),
        ("unit", Passed, 100, Unknown),
        ("lint", Passed, 60, Green),
        ("lint", Failed, 60, Unknown),
        ("lint", Failed, 61, Red),
        ("unit", Passed, 500, Red),
        ("lint", Passed, 62, Green),
    ] {
        repo = repo.hears(&named_check(name, "trunk", "a", status, time));
        assert_eq!(repo.record(HEALTH).status, expected, "{name} at {time}");
    }
}

/// The default branch fails at `bad`, which `above` is built on and `behind`
/// is not. `owner` is at it.
fn red_trunk() -> Repo {
    let owner = repo().with("owner", on("trunk", "bad", "bad"));
    let three = owner
        .with("above", on("topic", "1", "bad"))
        .with("behind", on("other", "2", "ok"));
    let pushed = three
        .pushed("trunk", "base", "ok")
        .pushed("trunk", "ok", "bad");
    pushed.checked("trunk", "bad", Failed, 1)
}

/// `behind` rebased onto it since, and pushed.
fn rebased_onto_red() -> Repo {
    let rebased = red_trunk().with("behind", on("other", "3", "bad"));
    rebased.pushed("other", "2", "3")
}

#[test]
fn a_red_default_branch_tells_the_sessions_whose_work_descends_from_its_head() {
    let red = red_trunk();
    assert_eq!(red.told(), [("above", Kind::Red)]);
    // The session on the red head hears its health key.
    assert_eq!(red.health("trunk"), result("red", "trunk", "bad"));
}

#[test]
fn a_session_that_rebases_onto_a_red_head_is_told_when_it_pushes() {
    assert_eq!(rebased_onto_red().told(), [("behind", Kind::Red)]);
}

#[test]
fn a_default_branch_green_again_tells_those_told_it_was_red() {
    let fixed = rebased_onto_red().pushed("trunk", "bad", "fixed");
    let green = fixed.checked("trunk", "fixed", Passed, 2);
    assert_eq!(
        green.told(),
        [("above", Kind::Green), ("behind", Kind::Green)]
    );
}

/// Two sessions are at a commit of trunk that failed.
fn red_for_two() -> Repo {
    let a = repo().with("a", on("trunk", "bad", "bad"));
    let both = a.with("b", on("trunk", "bad", "bad"));
    both.pushed("trunk", "base", "bad")
        .checked("trunk", "bad", Failed, 1)
}

#[test]
fn a_failure_two_sessions_are_at_is_no_ones_and_both_are_told() {
    assert_eq!(red_for_two().told(), [("a", Kind::Red), ("b", Kind::Red)]);
}

#[test]
fn a_red_branch_is_green_once_its_check_passes() {
    let green = red_for_two().checked("trunk", "bad", Passed, 2);
    assert_eq!(green.record(HEALTH).status, Green);
}

#[test]
fn a_renamed_repository_keeps_its_records_and_a_revoked_one_has_none() {
    let mut renamed = fact(Change::Renamed);
    renamed.slug = "new/name".into();
    let before = repo().pushed("trunk", "base", "head");
    let kept = before.state.records(None);
    let after = before.hears(&renamed);
    assert_eq!((after.told(), after.state.records(None)), (vec![], kept));
    assert_eq!(after.hears(&fact(Change::Revoked)).state.records(None), []);
}

/// `topic` failed at `a`, moved to `b` and is back at `a`.
fn returned() -> Repo {
    let failed = repo()
        .with("a", work().at("topic", "a"))
        .pushed("topic", "base", "a");
    let moved = failed
        .checked("topic", "a", Failed, 100)
        .pushed("topic", "a", "b");
    moved.pushed("topic", "b", "a")
}

#[test]
fn returning_to_an_old_head_requires_fresh_checks() {
    let returned = returned();
    assert_eq!(
        (returned.told(), returned.health("topic")),
        (vec![], unknown())
    );
    assert_eq!(returned.record("push/a").status, Pending);
}

#[test]
fn only_a_check_since_the_return_counts() {
    let green = result("green", "topic", "a");
    for (status, at, health) in [(Failed, 99, unknown()), (Passed, 101, green)] {
        let checked = returned().checked("topic", "a", status, at);
        assert_eq!((checked.told(), checked.health("topic")), (vec![], health));
    }
}

/// Trunk's head was stored from a commit it never had; GitHub's push of `a`
/// was missed, so the chain from the stored head is broken.
fn missed_push() -> Repo {
    repo()
        .pushed("trunk", "base", "topic")
        .pushed("trunk", "a", "b")
}

#[test]
fn a_head_stuck_on_another_branch_commit_moves_on_the_next_push() {
    assert_eq!(missed_push().head(), "b");
    assert_eq!(missed_push().pushed("trunk", "b", "c").head(), "c");
}

#[test]
fn late_deliveries_of_what_the_branch_moved_past_cannot_rewind_it() {
    for late in ["topic", "a", "b"] {
        let moved = missed_push().pushed("trunk", "b", "c");
        assert_eq!(moved.pushed("trunk", "base", late).head(), "c");
    }
}

const MANY: usize = 3 * PUSHES;

/// Commits `c1` on, each with a check of a commit whose push never comes.
fn many_pushes() -> Repo {
    (1..=MANY).fold(repo(), |repo, n| {
        let pushed = repo.pushed("trunk", &format!("c{}", n - 1), &format!("c{n}"));
        pushed.checked("trunk", &format!("early{n}"), Passed, n as u64)
    })
}

#[test]
fn a_branch_shows_only_its_latest_commits() {
    let pushes = many_pushes().state.default_pushes(MANY).into_iter();
    let latest = (0..PUSHES).map(|n| format!("c{}", MANY - n));
    assert!(pushes.map(|(record, _)| record.head).eq(latest));
}

#[test]
fn a_branch_forgets_older_commits_and_early_checks() {
    let trunk = &many_pushes().state.branches["trunk"];
    let early = ["early1", &format!("early{MANY}")].map(|head| trunk.pushes.contains_key(head));
    assert_eq!(
        [trunk.pushes.len(), trunk.superseded.len()],
        [2 * PUSHES; 2]
    );
    assert_eq!(early, [false, true]);
}

#[test]
fn the_commits_a_branch_just_left_stay_left() {
    let late = many_pushes().pushed("trunk", "c0", &format!("c{}", MANY - 1));
    assert_eq!(late.head(), format!("c{MANY}"));
}

#[test]
fn a_late_check_of_a_forgotten_commit_shows_nowhere() {
    let late = many_pushes().checked("trunk", "c1", Failed, 1000);
    assert_eq!(late.state.records(Some("push/c1")), []);
}

#[test]
fn an_early_check_that_is_kept_counts_once_its_push_comes() {
    let arrived = many_pushes().pushed("trunk", &format!("c{MANY}"), &format!("early{MANY}"));
    assert_eq!(arrived.record(HEALTH).status, Green);
}

/// Git's null ID: 40 zeros, or 64 in a SHA-256 repository.
fn nulls() -> [String; 2] {
    [40, 64].map(|length| "0".repeat(length))
}

/// Trunk failed at `bad` and was deleted, and then its push came again.
fn deleted(null: &str) -> Repo {
    let session = repo().with("a", work().at("trunk", "bad"));
    let failed = session
        .pushed("trunk", "base", "bad")
        .checked("trunk", "bad", Failed, 1);
    failed
        .pushed("trunk", "bad", null)
        .pushed("trunk", "base", "bad")
}

#[test]
fn a_deleted_branch_has_no_health_and_no_head() {
    for null in nulls() {
        let deleted = deleted(&null);
        assert_eq!(
            (deleted.told(), deleted.state.health_keys().len()),
            (vec![], 0)
        );
        assert_eq!(deleted.state.records(Some(HEAD)), []);
        assert_eq!(deleted.record("push/bad").status, Failed);
    }
}

#[test]
fn a_deleted_branch_can_be_made_again() {
    for null in nulls() {
        assert_eq!(deleted(&null).pushed("trunk", &null, "new").head(), "new");
    }
}

#[test]
fn a_deleted_default_branch_leaves_the_dashboard() {
    let deleted = deleted(&nulls()[0]);
    assert_eq!(deleted.state.default_branch_records(), []);
    assert_eq!(deleted.pushes(), []);
}

/// Another branch failed at a commit trunk doesn't have yet.
fn before_the_first_push() -> Repo {
    let topic = repo()
        .pushed("topic", "base", "a")
        .checked("topic", "a", Failed, 10);
    topic.checked("trunk", "future", Passed, 1)
}

/// Trunk's two pushes, whose checks came in the other order.
fn two_pushes() -> Repo {
    let both = before_the_first_push()
        .pushed("trunk", "base", "a")
        .pushed("trunk", "a", "z");
    both.checked("trunk", "z", Failed, 11)
        .checked("trunk", "a", Passed, 12)
}

#[test]
fn the_dashboard_shows_nothing_before_the_default_branch_is_pushed() {
    let early = before_the_first_push();
    assert_eq!(
        (early.state.default_branch_records(), early.pushes()),
        (vec![], vec![])
    );
}

#[test]
fn the_dashboard_orders_pushes_as_they_came_even_after_late_checks() {
    let rows = [
        (push_record("z", 6, Failed), Some(5)),
        (push_record("a", 7, Passed), Some(4)),
    ];
    assert_eq!(two_pushes().pushes(), rows);
    assert_eq!(two_pushes().state.default_pushes(1), rows[..1]);
    assert_eq!(two_pushes().state.default_pushes(0), []);
}

#[test]
fn a_commit_that_differs_between_branches_is_unknown() {
    assert_eq!(two_pushes().record("push/a").status, Unknown);
}

#[test]
fn the_dashboard_pins_the_default_branchs_head_and_health() {
    let repo = two_pushes();
    let pinned = [HEAD, HEALTH].map(|key| repo.record(key));
    assert_eq!(repo.state.default_branch_records(), pinned);
    assert_eq!(pinned[1].status, Red);
}

/// Rows saved before pushes kept their time.
fn legacy() -> Repo {
    let two = repo()
        .pushed("trunk", "base", "old")
        .pushed("trunk", "old", "new");
    let mut repo = two.checked("trunk", "old", Passed, 10);
    let mut rows = repo.state.rows().unwrap();
    let trunk = rows.branches.get_mut("trunk").unwrap();
    let mut pushes: Json = serde_json::from_str(&trunk.pushes).unwrap();
    for push in pushes.as_object_mut().unwrap().values_mut() {
        push.as_object_mut().unwrap().remove("push_position");
    }
    trunk.pushes = pushes.to_string();
    repo.state = State::from_rows(&rows).unwrap();
    repo
}

#[test]
fn legacy_checks_cannot_supply_a_missing_push_time() {
    let rows = [
        (push_record("new", 2, Unknown), Some(2)),
        (push_record("old", 3, Passed), None),
    ];
    assert_eq!(legacy().pushes(), rows);
}

#[test]
fn a_legacy_head_keeps_the_time_its_branch_knew() {
    let next = legacy().pushed("trunk", "new", "next");
    assert_eq!(next.pushes()[1].1, Some(2));
}

#[test]
fn a_legacy_commit_pushed_again_gets_a_time_and_one_row() {
    let again = legacy()
        .pushed("trunk", "new", "next")
        .pushed("trunk", "next", "old");
    let rows = again.pushes();
    assert_eq!(
        (rows.len(), &rows[0]),
        (3, &(push_record("old", 5, Unknown), Some(5)))
    );
}

/// Trunk's only push, whose failure came before it.
fn early_result() -> Repo {
    let session = repo().with("target", work().at("trunk", "bad"));
    session
        .checked("trunk", "bad", Failed, 100)
        .pushed("trunk", "base", "bad")
}

#[test]
fn an_early_result_keeps_its_time_without_backdating_the_wake() {
    let arrived = early_result();
    assert_eq!(
        (arrived.told(), arrived.health("trunk")),
        (vec![], result("red", "trunk", "bad"))
    );
    assert_eq!(arrived.record("push/bad").position, 2);
    assert_eq!(arrived.pushes(), [(push_record("bad", 1, Failed), Some(2))]);
}

#[test]
fn an_early_result_does_not_count_for_a_retry() {
    let retried = || {
        early_result()
            .pushed("trunk", "bad", "next")
            .pushed("trunk", "next", "bad")
    };
    let passed = retried().checked("trunk", "bad", Passed, 101);
    assert_eq!(
        retried().pushes()[0],
        (push_record("bad", 4, Unknown), Some(4))
    );
    assert_eq!(passed.pushes()[0], (push_record("bad", 5, Passed), Some(4)));
}

#[test]
fn the_dashboard_shows_pending_only_for_a_report_that_says_so() {
    let pushed = || repo().pushed("trunk", "base", "a");
    let checked = |status| pushed().checked("trunk", "a", status, 50);
    let shown =
        [pushed(), checked(Pending), checked(Unknown)].map(|repo| repo.pushes()[0].0.status);
    assert_eq!(shown, [Unknown, Pending, Unknown]);
}

#[test]
fn a_report_on_an_earlier_attempt_is_not_pending() {
    let pending = repo()
        .pushed("trunk", "base", "a")
        .checked("trunk", "a", Pending, 50);
    let retried = pending.pushed("trunk", "a", "b").pushed("trunk", "b", "a");
    assert_eq!(retried.pushes()[0].0.status, Unknown);
    assert_eq!(retried.state.default_checks().count(), 0);
}

/// Each review key: its value, and whom it is about.
fn reviews(facts: &[Fact]) -> Vec<(String, Json, Option<About>)> {
    let repo = facts.iter().fold(repo(), |repo, fact| repo.hears(fact));
    assert_eq!(repo.told(), []);
    let keys = repo.state.review_keys().into_iter();
    keys.map(|(key, held)| (key, held.value, held.about))
        .collect()
}

fn asked() -> Fact {
    review(5, "Casey", Verdict::ChangesRequested)
}

fn row(by: &str, word: &str, about: Option<fn(String) -> About>) -> (String, Json, Option<About>) {
    let about = about.map(|about| about("Topic/Login".into()));
    (format!("topic/login/{by}"), word.into(), about)
}

#[test]
fn a_verdict_by_a_person_wakes_and_comments_and_bots_only_note() {
    let comment = review(6, "Casey", Verdict::Commented);
    let bot = review(7, "helper[bot]", Verdict::ChangesRequested);
    let rows = [
        row("casey", "changes requested", Some(About::Branch)),
        row("casey/comments", "commented", Some(About::Note)),
        row("helper-bot", "changes requested", Some(About::Note)),
    ];
    assert_eq!(reviews(&[asked(), comment, bot]), rows);
}

#[test]
fn an_earlier_review_delivered_late_changes_nothing() {
    for verdict in [Verdict::Approved, Verdict::Dismissed] {
        let late = reviews(&[asked(), review(4, "Casey", verdict)]);
        assert_eq!(
            late,
            [row("casey", "changes requested", Some(About::Branch))]
        );
    }
}

#[test]
fn a_review_dismissed_is_about_no_one() {
    let dismissed = reviews(&[asked(), review(5, "Casey", Verdict::Dismissed)]);
    assert_eq!(dismissed, [row("casey", "dismissed", None)]);
}

#[test]
fn only_falling_out_of_the_merge_queue_wakes() {
    let left = Pull::Left("ci failure".into());
    let about = About::Branch("topic".into());
    for (state, word, detail, about) in [
        (Pull::Queued, "queued", None, None),
        (left, "left", Some("ci failure".into()), Some(about)),
    ] {
        let held = repo()
            .hears(&pull(state))
            .state
            .merge_queue_keys()
            .remove("topic")
            .unwrap();
        assert_eq!(
            (held.value, held.detail, held.about),
            (word.into(), detail, about)
        );
    }
}

#[test]
fn closing_a_pull_request_clears_its_place_in_the_merge_queue() {
    let closed = repo().hears(&pull(Pull::Queued)).hears(&pull(Pull::Closed));
    assert_eq!(closed.state.merge_queue_keys().len(), 0);
}

#[test]
fn a_red_branch_says_where_a_check_failed_until_it_recovers() {
    let mut failed = check("topic", "a", Failed, 1);
    let Change::Check { at, .. } = &mut failed.change else {
        unreachable!()
    };
    *at = Some("src/app.rs line 42".into());
    let detail = |repo: &Repo| repo.state.health_keys()["topic"].detail.clone();
    let red = repo().pushed("topic", "0", "a").hears(&failed);
    assert_eq!(detail(&red).as_deref(), Some("src/app.rs line 42"));
    assert_eq!(detail(&red.checked("topic", "a", Passed, 2)), None);
}
