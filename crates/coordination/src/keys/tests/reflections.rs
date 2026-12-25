//! Keys Substate and the integrations set: sessions, reviews, CI's results.
use super::*;

impl Board {
    /// The source reports exactly these keys, under the scopes of its grant.
    fn reported(self, source: &str, scopes: &[&str], keys: &[(&str, Reported)]) -> Self {
        let scopes: Vec<_> = scopes.iter().map(ToString::to_string).collect();
        let keys = keys
            .iter()
            .map(|(key, report)| ((*key).into(), report.clone()));
        self.next(|store, ctx| {
            store.reflect_source(source, &scopes, keys.collect(), ctx);
        })
    }

    /// Substate says exactly this under one of its families.
    fn reflected(self, family: &str, key: &str, value: BuiltIn) -> Self {
        self.next(|store, ctx| store.reflect(family, [(key.into(), value)].into(), ctx))
    }

    fn overlaps(&self, session: &str) -> Json {
        self.value(&format!("substate/sessions/{session}")).unwrap()["overlaps"].clone()
    }
}

fn report(value: &str) -> Reported {
    Reported {
        value: value.into(),
        ..Reported::default()
    }
}

/// Two computers each have a session called `login`, one of which meets `a`.
fn two_logins() -> Board {
    let named = |path, name| work().and(path, Unknown).named(name);
    let board = board()
        .with("b", named("src/a", "Login"))
        .with("c", named("src/ab", "login"));
    board
        .watches("d", &["substate/sessions/**"])
        .next(Store::reflect_sessions)
}

#[test]
fn a_session_is_a_key_by_its_name_that_says_where_it_overlaps() {
    let login = two_logins().record("substate/sessions/login");
    let value = login.value.unwrap();
    assert_eq!(
        (login.source.id.as_str(), &value["id"]),
        ("substate", &"b".into())
    );
    assert_eq!(value["overlaps"], json!([{"path": "src/a", "with": ["a"]}]));
    assert_eq!(value.get("state"), None);
}

#[test]
fn a_name_taken_on_another_computer_gets_a_suffix() {
    let second = two_logins().value("substate/sessions/login-2").unwrap();
    assert_eq!(
        (&second["id"], &second["overlaps"]),
        (&"c".into(), &json!([]))
    );
}

#[test]
fn sessions_that_did_not_change_are_not_published_again() {
    let once = two_logins();
    let again = once.clone().next(Store::reflect_sessions);
    assert_eq!(once.told("d").len(), 5);
    assert_eq!(again.store.position(), once.store.position());
}

#[test]
fn sessions_in_one_checkout_report_the_same_edits_which_is_no_overlap() {
    let edits = || work().and("src/a", Unknown).checkout('c');
    let together = board().with("a", edits()).with("b", edits());
    assert_eq!(
        together.next(Store::reflect_sessions).overlaps("b"),
        json!([])
    );
}

#[test]
fn a_session_that_ends_is_cleared_and_overlaps_no_one() {
    let ended = two_logins().without("a").next(Store::reflect_sessions);
    assert_eq!(ended.value("substate/sessions/a"), None);
    assert_eq!(ended.overlaps("login"), json!([]));
}

#[test]
fn a_session_cannot_set_what_substate_does() {
    let reason = two_logins().refuses("a", set("substate/sessions/a", "x"));
    assert_eq!(reason, "reserved key");
}

/// Who is told, of `d` and `e`, that a branch at commit `a` landed.
fn told_of_landing(board: Board, about: Option<About>) -> [usize; 2] {
    let landed = Reported {
        about,
        ..report("landed")
    };
    let board = board.reported("ci", &[KEY], &[(KEY, landed)]);
    ["d", "e"].map(|name| board.told(name).len())
}

/// Nobody watches, and `d` is at commit `a`.
fn at_head() -> Board {
    board().with("d", work().at("fix-login", &sha('a')))
}

#[test]
fn a_source_status_wakes_the_session_it_is_about() {
    let about = About::Head("fix-login".into(), sha('a'));
    assert_eq!(told_of_landing(at_head(), Some(about)), [1, 0]);
}

#[test]
fn a_source_status_about_no_ones_work_wakes_no_one() {
    let other_branch = About::Head("other".into(), sha('a'));
    let other_commit = About::Head("fix-login".into(), sha('b'));
    for about in [None, Some(other_branch), Some(other_commit)] {
        assert_eq!(told_of_landing(at_head(), about), [0, 0]);
    }
}

#[test]
fn two_sessions_on_one_branch_have_no_single_owner() {
    let both = at_head().with("e", work().at("fix-login", &sha('a')));
    let about = About::Head("fix-login".into(), sha('a'));
    assert_eq!(told_of_landing(both, Some(about)), [0, 0]);
}

#[test]
fn a_result_finds_a_session_whose_host_is_not_github() {
    let behind = work().branch("topic").on(&sha('b'));
    let ahead = behind.clone().holding("ac");
    for (work, commit, found) in [
        (&behind, 'b', true),
        (&ahead, 'a', true),
        (&ahead, 'b', false),
    ] {
        let sessions = [(id("a"), work.clone())].into();
        let about = About::Head("topic".into(), sha(commit));
        assert_eq!(crate::routing::reached(&about, &sessions).is_some(), found);
    }
}

/// `a` is on `topic`, where a review with this link is the latest.
fn reviewed(board: Board, link: &str, about: fn(String) -> About) -> Board {
    let review = BuiltIn {
        value: "changes requested".into(),
        link: Some(link.into()),
        about: Some(about("topic".into())),
        ..BuiltIn::default()
    };
    board.reads("a").reflected("reviews", "topic/casey", review)
}

fn on_topic() -> Board {
    board().with("a", work().branch("topic"))
}

fn kinds(board: &Board) -> Vec<Kind> {
    board.notices("a").iter().map(|n| n.kind).collect()
}

#[test]
fn news_of_a_branch_finds_the_session_on_it() {
    let wakes = reviewed(on_topic(), "one", About::Branch);
    let notes = reviewed(on_topic(), "one", About::Note);
    assert_eq!(
        (kinds(&wakes), kinds(&notes)),
        (vec![Kind::Changed], vec![Kind::Noted])
    );
}

#[test]
fn the_same_review_is_no_news_and_the_next_by_the_same_person_is() {
    let first = reviewed(on_topic(), "one", About::Branch);
    let same = reviewed(first, "one", About::Branch);
    assert_eq!(kinds(&same), []);
    assert_eq!(
        kinds(&reviewed(same, "two", About::Branch)),
        [Kind::Changed]
    );
}

#[test]
fn news_of_a_branch_two_sessions_are_on_wakes_neither() {
    let both = on_topic().with("b", work().branch("topic"));
    let reviewed = reviewed(both, "one", About::Branch);
    assert_eq!((reviewed.told("a").len(), reviewed.told("b").len()), (0, 0));
}

#[test]
fn reflecting_a_family_clears_only_what_substate_wrote() {
    let role = |value| BuiltIn {
        value,
        ..BuiltIn::default()
    };
    // A role key from before 0.5.0, which Substate wrote itself.
    let old = board().reflected("roles", "old", role(json!({"key": "a"})));
    let defined = old.sets(
        "a",
        "substate/roles/fixer",
        json!({"key": KEY, "is": "red"}),
    );
    let board = defined.reflected("roles", "fixer/work", role(json!({"work": []})));
    let held = ["old", "fixer", "fixer/work"]
        .map(|role| board.value(&format!("substate/roles/{role}")).is_some());
    assert_eq!(held, [false, true, true]);
}

/// Sessions set issues before Linear took them over, reporting one.
fn taken_over() -> Board {
    let set = board()
        .sets("a", "issue/linear/1", "mine")
        .sets("a", "issue/linear/2", "stale");
    let kept = set.sets("a", "issue/other", "kept");
    let ruled = kept.does("a", rule("issue/linear/ready", &["deploy/*"]));
    ruled.reported(
        "linear",
        &["issue/linear/**"],
        &[("issue/linear/1", report("started"))],
    )
}

#[test]
fn a_source_takes_the_keys_its_grant_names() {
    let one = taken_over().record("issue/linear/1");
    assert_eq!(one.value, Some("started".into()));
    assert_eq!(
        (one.source.kind, one.source.id.as_str()),
        (Writer::Source, "linear")
    );
}

#[test]
fn a_source_clears_what_it_does_not_report_and_nothing_beyond_its_scope() {
    let board = taken_over();
    assert_eq!(board.value("issue/linear/2"), None);
    assert_eq!(board.value("issue/other"), Some("kept".into()));
    assert!(!board.store.rules.contains_key("issue/linear/ready"));
}

#[test]
fn only_the_source_sets_the_keys_in_its_scope() {
    let ruled = rule("issue/linear/9", &["deploy/*"]);
    for op in [
        set("issue/linear/1", "x"),
        set("issue/linear/9", "x"),
        ruled,
    ] {
        assert_eq!(taken_over().refuses("a", op), SOURCE_SETS);
    }
}

#[test]
fn deleting_every_key_leaves_a_rules_and_the_proposal() {
    let full = ci()
        .sets("a", "design/old", "x")
        .sets("a", "dashboard/proposal", "x")
        .does("a", rule("ready", &["design/*"]));
    let mut names = BTreeSet::new();
    let bare = full.next(|store, ctx| names = store.delete(&id("a"), "**", ctx));
    assert!(names.is_superset(&["design/old", "land/topic"].map(String::from).into()));
    assert_eq!(
        (bare.value("land/topic"), bare.value("design/old")),
        (None, None)
    );
    assert!(
        ["ready", "dashboard/proposal"]
            .iter()
            .all(|key| bare.value(key).is_some())
    );
}

#[test]
fn a_key_beside_a_sources_scope_is_free() {
    let free = taken_over().sets("a", "issue/other", "free");
    assert_eq!(free.value("issue/other"), Some("free".into()));
}

#[test]
fn a_source_that_is_gone_gives_its_keys_up_cleared() {
    let gone = taken_over().reported("linear", &[], &[]);
    let free = gone.clone().sets("a", "issue/linear/1", "free");
    assert_eq!(gone.value("issue/linear/1"), None);
    assert_eq!(free.value("issue/linear/1"), Some("free".into()));
}

#[test]
fn a_source_owns_its_scope_before_it_reports() {
    let owned = board()
        .sets("a", "issue/1", "mine")
        .reported("linear", &["issue/**"], &[]);
    assert_eq!(owned.store.position(), owned.step);
    assert_eq!(owned.value("issue/1"), None);
    assert_eq!(owned.refuses("a", set("issue/2", "x")), SOURCE_SETS);
}

#[test]
fn owning_an_empty_scope_is_a_change_to_save() {
    let owned = board().reported("linear", &["issue/**"], &[]);
    assert_eq!(owned.store.position(), 1);
}

#[test]
fn a_report_that_changes_nothing_wakes_no_one() {
    let open =
        |board: Board| board.reported("linear", &["issue/**"], &[("issue/1", report("open"))]);
    let once = open(board().watches("b", &["issue/**"])).reads("b");
    let again = open(once);
    assert_eq!(
        (again.told("b").len(), again.record("issue/1").version),
        (0, 1)
    );
}

fn landing() -> Reported {
    Reported {
        commit: Some(sha('a')),
        detail: Some("Fix the parser".into()),
        link: Some("https://ci.example/builds/7".into()),
        ..report("landed")
    }
}

/// CI's grant names every landing and one key.
fn ci() -> Board {
    let keys = [("land/topic", landing()), ("master", report("ok"))];
    let board = board()
        .sets("a", "master", "ok")
        .sets("a", "landings", "held");
    board.reported("ci", &["land/**", "master"], &keys)
}

#[test]
fn a_source_says_each_landing_it_reports_once() {
    let mut store = Store::default();
    let mut landings = || {
        let keys = [("land/topic".into(), landing())].into();
        store.reflect_source("ci", &["land/**".into()], keys, &board().context())
    };
    assert_eq!(landings(), [("topic".into(), sha('a'))]);
    assert_eq!(landings(), []);
}

#[test]
fn a_source_says_more_of_a_value_and_where_to_read_about_it() {
    let land = ci().record("land/topic");
    let told = (land.detail.as_deref(), land.link.as_deref());
    assert_eq!(
        told,
        (Some("Fix the parser"), Some("https://ci.example/builds/7"))
    );
}

#[test]
fn a_source_owns_every_key_its_scope_lists_and_no_other() {
    assert_eq!(ci().record("master").source.kind, Writer::Source);
    assert_eq!(ci().refuses("a", set("land/other", "x")), SOURCE_SETS);
    assert_eq!(
        ci().sets("a", "landings", "free").value("landings"),
        Some("free".into())
    );
}

#[test]
fn dropping_one_scope_gives_up_its_keys_and_keeps_the_rest() {
    let dropped = ci().reported("ci", &["master"], &[("master", report("ok"))]);
    let free = dropped.clone().sets("a", "land/topic", "mine");
    assert_eq!(dropped.value("land/topic"), None);
    assert_eq!(dropped.refuses("a", set("master", "x")), SOURCE_SETS);
    assert_eq!(free.value("land/topic"), Some("mine".into()));
}
