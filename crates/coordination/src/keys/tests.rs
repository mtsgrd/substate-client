use super::*;
use substate_protocol::ReportId;

const KEY: &str = "deploy/web";

fn id(name: &str) -> SessionId {
    SessionId(name.into())
}

fn active() -> BTreeMap<SessionId, WorkingSet> {
    [
        ("a", "src/a"),
        ("b", "src/a"),
        ("c", "src/ab"),
        ("d", "src/d"),
        ("e", "src/e"),
    ]
    .into_iter()
    .map(|(name, path)| {
        (
            id(name),
            WorkingSet {
                repository_name: None,
                task_title: None,
                session_name: None,
                doing: None,
                tool: None,
                tool_session: None,
                insertions: Default::default(),
                cherry_picks: Default::default(),
                bases: BTreeMap::new(),
                rebased: Default::default(),
                landed: None,
                pushed: false,
                branch: None,
                default_branch: None,
                commits: Vec::new(),
                checkout: None,
                origins: BTreeMap::new(),
                git: None,
                report: ReportId("r".into()),
                base: "base".into(),
                files: BTreeMap::from([(path.into(), None)]),
            },
        )
    })
    .collect()
}

fn set(status: &str, version: Option<u64>) -> Operation {
    set_at(status, version, None)
}

fn set_at(status: &str, version: Option<u64>, commit: Option<String>) -> Operation {
    Operation::Set {
        key: KEY.into(),
        value: status.into(),
        commit,
        detail: Some("latest result".into()),
        link: Some("https://example.test/1".into()),
        if_version: version,
    }
}

fn subscribe(key: &str) -> Operation {
    Operation::Subscribe {
        keys: vec![key.into()],
        heard: vec![],
        read: Default::default(),
        once: false,
    }
}

fn state(key: &str) -> Operation {
    Operation::State {
        key: Some(key.into()),
    }
}

fn context(now: u64, active: &BTreeMap<SessionId, WorkingSet>) -> Context<'_> {
    Context {
        position: now + 10,
        now,
        active,
    }
}

impl Store {
    fn run(&mut self, name: &str, op: Operation, now: u64) -> Vec<Record> {
        self.apply(&id(name), op, &context(now, &active())).unwrap()
    }

    fn one(&mut self, name: &str, op: Operation, now: u64) -> Record {
        let mut records = self.run(name, op, now);
        assert_eq!(records.len(), 1);
        records.pop().unwrap()
    }

    fn rejected(&mut self, name: &str, op: Operation, now: u64) -> &'static str {
        let before = serde_json::to_string(self).unwrap();
        let reason = self
            .apply(&id(name), op, &context(now, &active()))
            .unwrap_err();
        assert_eq!(serde_json::to_string(self).unwrap(), before);
        reason
    }

    fn restore(&mut self) {
        let json = serde_json::to_string(self).unwrap();
        *self = serde_json::from_str(&json).unwrap();
        assert_eq!(serde_json::to_string(self).unwrap(), json);
    }

    fn events(&self, name: &str) -> Vec<(u64, Kind)> {
        self.notices(&id(name), 0)
            .into_iter()
            .map(|n| (n.position, n.kind))
            .collect()
    }
}

#[test]
fn conditional_updates_publish_only_committed_versions() {
    let mut store = Store::default();
    assert!(store.run("a", state(KEY), 0).is_empty());
    assert_eq!(store.position(), 0);
    store.rejected("a", set("started", Some(1)), 1);
    let first = store.one("a", set("started", Some(0)), 2);
    assert_eq!((first.version, first.position), (1, 12));
    assert_eq!(
        first.source,
        Source {
            kind: Writer::Session,
            id: "a".into(),
            at: 2
        }
    );
    assert_eq!(store.one("b", state(KEY), 3), first);
    store.rejected("b", set("failed", Some(0)), 4);
    let next = store.one("b", set("passed", Some(1)), 5);
    store.restore();
    store.rejected("a", set("lost", Some(1)), 6);
    assert_eq!((next.version, store.position()), (2, 15));
    assert_eq!(store.run("c", Operation::State { key: None }, 7), [next]);
    assert_eq!(store.one("c", set("started", None), 8).version, 3);
}

#[test]
fn only_changing_the_commit_publishes_a_new_version_and_wakes_interested_sessions() {
    let mut store = Store::default();
    let first = "a".repeat(40);
    let next = "b".repeat(40);
    store.run("d", subscribe(KEY), 0);
    store.run("a", set_at("ready", Some(0), Some(first.clone())), 1);
    store.restore();
    let previous = store.one("a", state(KEY), 2);
    let updated = store.one("a", set_at("ready", Some(1), Some(next.clone())), 3);
    assert_eq!(previous.commit, Some(first));
    assert_eq!(updated.commit, Some(next));
    assert_eq!((updated.version, updated.position), (2, 13));
    let changes = store.notices(&id("d"), previous.position);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].position, updated.position);
    // Nobody else watches the key.
    assert!(store.events("b").is_empty());
    assert!(store.events("a").is_empty());
    assert!(store.events("c").is_empty());
    store.rejected("a", set("ready", Some(1)), 4);
    store.restore();
    assert_eq!(store.one("b", state(KEY), 5), updated);
}

#[test]
fn older_stored_statuses_without_a_commit_remain_readable() {
    let mut store = Store::default();
    let original = store.one("a", set("running", None), 1);
    let legacy = serde_json::to_value(store).unwrap();
    assert!(
        legacy["entries"][KEY]["value"]["Custom"]
            .get("commit")
            .is_none()
    );
    let mut restored: Store = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.one("b", state(KEY), 2), original);
    assert_eq!(original.commit, None);
}

#[test]
fn exact_subscriptions_coalesce_without_own_echoes() {
    let mut store = Store::default();
    store.run("a", subscribe(KEY), 1);
    store.run("b", subscribe(KEY), 2);
    store.run("d", subscribe(KEY), 3);
    store.run("e", subscribe("deploy"), 4);
    store.run("a", set("started", None), 5);
    store.run("a", set("passed", None), 6);
    store.restore();
    for name in ["a", "c", "e"] {
        assert!(store.events(name).is_empty());
    }
    for name in ["b", "d"] {
        assert_eq!(
            store.notices(&id(name), 0),
            [Notice {
                key: KEY.into(),
                status: "passed".into(),
                position: 16,
                kind: Kind::Changed,
                commit: None,
                told: vec![],
                messages: vec![],
                deploy: None,
                standing: false,
                no_deploy: false,
                detail: None,
                link: None,
            }]
        );
        assert!(store.notices(&id(name), 16).is_empty());
    }
    store.run("d", Operation::End, 7);
    store.run("b", set("done", None), 8);
    assert!(store.events("b").is_empty());
    assert!(store.events("d").is_empty());
    assert_eq!(store.events("a"), [(18, Kind::Changed)]);
}

fn json(value: serde_json::Value, version: Option<u64>) -> Operation {
    Operation::Set {
        key: KEY.into(),
        value,
        commit: None,
        detail: None,
        link: None,
        if_version: version,
    }
}

#[test]
fn a_key_holds_any_json_and_tells_its_watchers() {
    let mut store = Store::default();
    store.run(
        "b",
        Operation::Subscribe {
            keys: vec![KEY.into()],
            heard: vec![],
            read: Default::default(),
            once: false,
        },
        1,
    );
    let value = serde_json::json!({"ranges": [[10, 40]], "known": true});
    let written = store.one("a", json(value.clone(), Some(0)), 2);
    assert_eq!(written.version, 1);
    assert_eq!(written.value.as_ref(), Some(&value));
    assert_eq!(written.status, r#"{"ranges":[[10,40]],"known":true}"#);
    assert_eq!(store.events("b"), [(12, Kind::Changed)]);
    let word = store.one("a", set("ready", Some(1)), 3);
    assert_eq!(word.value, Some("ready".into()));
    assert_eq!(word.status, "ready");
}

#[test]
fn null_clears_a_key_and_keeps_its_version() {
    let mut store = Store::default();
    let null = || serde_json::Value::Null;
    assert_eq!(
        store.rejected("a", json(null(), Some(0)), 2),
        "no value to clear"
    );
    store.one("a", json(3.into(), Some(0)), 4);
    assert_eq!(store.rejected("b", json(null(), Some(0)), 5), STALE);
    let cleared = store.one("b", json(null(), Some(1)), 6);
    assert_eq!((cleared.version, cleared.status.as_str()), (2, "cleared"));
    assert!(cleared.value.is_none());
    assert_eq!(store.one("a", state(KEY), 7), cleared);
    assert_eq!(
        store.rejected("a", json(null(), None), 8),
        "no value to clear"
    );
    assert_eq!(store.rejected("a", json(4.into(), Some(1)), 9), STALE);
    assert_eq!(store.one("a", json(4.into(), Some(2)), 10).version, 3);
}

#[test]
fn a_source_status_wakes_only_the_one_session_it_is_about() {
    let head = "ab12".repeat(10);
    let on = |active: &mut BTreeMap<SessionId, WorkingSet>, name: &str, at: &str| {
        active.get_mut(&id(name)).unwrap().git = Some(substate_protocol::github::GitContext {
            slug: "example/project".into(),
            branch: Some("fix-login".into()),
            head: at.into(),
            upstream_head: None,
        });
    };
    // Sessions d and e edit no reported path and watch nothing.
    let woken = |active: &BTreeMap<SessionId, WorkingSet>, built: Option<(&str, &str)>| {
        let mut store = Store::default();
        let landed = Reported {
            about: built.map(|(branch, head)| {
                substate_protocol::keys::About::Head(branch.to_owned(), head.to_owned())
            }),
            ..report("landed")
        };
        store.reflect_source(
            "ci",
            &scopes(&[KEY]),
            BTreeMap::from([(KEY.to_owned(), landed)]),
            &context(1, active),
        );
        (store.events("d"), store.events("e"))
    };
    let built = Some(("fix-login", head.as_str()));
    let mut active = active();
    on(&mut active, "d", &head);
    assert_eq!(woken(&active, built), (vec![(11, Kind::Changed)], vec![]));
    // Without the branch and commit it's about, nobody is told unasked.
    assert_eq!(woken(&active, None), (vec![], vec![]));
    // Another branch, or a commit the session is not at, is not its work.
    assert_eq!(
        woken(&active, Some(("other", head.as_str()))),
        (vec![], vec![])
    );
    let moved = "cd34".repeat(10);
    assert_eq!(
        woken(&active, Some(("fix-login", moved.as_str()))),
        (vec![], vec![])
    );
    // Two sessions on one branch cannot name a single owner.
    on(&mut active, "e", &head);
    assert_eq!(woken(&active, built), (vec![], vec![]));
}

#[test]
fn a_watch_covers_a_prefix_and_first_tells_what_a_key_already_holds() {
    let mut store = Store::default();
    let named = |key: &str, value: &str| Operation::Set {
        key: key.into(),
        value: value.into(),
        commit: None,
        detail: None,
        link: None,
        if_version: None,
    };
    store.one("a", named(KEY, "ready"), 1);
    store.one("a", named("deployed", "no"), 2);
    let watch = |keys: &[&str]| Operation::Subscribe {
        keys: keys.iter().map(|key| (*key).into()).collect(),
        heard: vec![],
        read: Default::default(),
        once: false,
    };
    // A late watcher hears the current value once, at the position it began.
    store.run("b", watch(&["deploy/**"]), 3);
    assert_eq!(store.events("b"), [(13, Kind::Changed)]);
    assert_eq!(store.notices(&id("b"), 13), []);
    // Watching the same names again repeats nothing. The writer hears nothing.
    store.run("b", watch(&["deploy/**"]), 4);
    store.run("a", watch(&["deploy/**"]), 5);
    assert_eq!(store.notices(&id("b"), 13), []);
    assert_eq!(store.events("a"), []);
    // A later change under the prefix wakes it. A neighbouring name does not.
    store.one("a", named("deploy/api", "ready"), 6);
    store.one("a", named("deployed", "yes"), 7);
    let told: Vec<_> = store
        .notices(&id("b"), 13)
        .into_iter()
        .map(|n| n.key)
        .collect();
    assert_eq!(told, ["deploy/api"]);
    // Watching another key adds it. The first stays watched.
    store.run("b", watch(&["release/**"]), 8);
    store.one("a", named("deploy/web", "failed"), 9);
    store.one("a", named("release/web", "cut"), 10);
    let told: Vec<_> = store
        .notices(&id("b"), 17)
        .into_iter()
        .map(|n| n.key)
        .collect();
    assert_eq!(told, ["deploy/web", "release/web"]);
}

fn named(key: &str, value: &str) -> Operation {
    Operation::Set {
        key: key.into(),
        value: value.into(),
        commit: None,
        detail: None,
        link: None,
        if_version: None,
    }
}

fn watch(keys: &[&str], once: bool) -> Operation {
    Operation::Subscribe {
        keys: keys.iter().map(|key| (*key).into()).collect(),
        heard: vec![],
        read: Default::default(),
        once,
    }
}

fn unwatch(keys: &[&str]) -> Operation {
    Operation::Unsubscribe {
        keys: keys.iter().map(|key| (*key).into()).collect(),
    }
}

fn told(store: &Store, name: &str, after: u64) -> Vec<String> {
    store
        .notices(&id(name), after)
        .into_iter()
        .map(|n| n.key)
        .collect()
}

#[test]
fn unwatching_drops_exactly_the_names_given_and_says_which_were_not_watched() {
    let mut store = Store::default();
    store.run("b", watch(&["deploy/**", KEY], false), 1);
    let answer = store.run("b", unwatch(&["deploy/**", "build/**"]), 2);
    let not_watched: Vec<_> = answer
        .iter()
        .map(|r| (r.key.as_str(), r.status.as_str()))
        .collect();
    assert_eq!(
        not_watched,
        [("build/**", substate_protocol::keys::NOT_WATCHED)]
    );
    // The name it still watches wakes it; the one it dropped doesn't.
    store.one("a", named("deploy/api", "ready"), 3);
    store.one("a", named(KEY, "ready"), 4);
    assert_eq!(told(&store, "b", 12), [KEY]);
    assert!(store.run("b", unwatch(&[KEY]), 5).is_empty());
    store.one("a", named(KEY, "failed"), 6);
    assert_eq!(told(&store, "b", 14), Vec::<String>::new());
    // A watch dropped before it told what the key holds tells nothing.
    store.run("c", watch(&[KEY], false), 7);
    store.run("c", unwatch(&[KEY]), 8);
    assert_eq!(store.events("c"), []);
    assert!(store.subscriptions.is_empty());
    let empty = store.rejected("b", unwatch(&[]), 9);
    assert_eq!(empty, "name a key to stop watching");
}

#[test]
fn a_watch_once_ends_with_the_first_change_that_wakes_the_session() {
    let mut store = Store::default();
    store.one("a", named(KEY, "deploying"), 1);
    // Telling what the key holds doesn't end it; the next change does.
    store.run("b", watch(&[KEY], true), 2);
    assert_eq!(store.events("b"), [(12, Kind::Changed)]);
    store.one("a", named(KEY, "deployed"), 3);
    assert_eq!(told(&store, "b", 12), [KEY]);
    store.one("a", named(KEY, "deploying"), 4);
    assert_eq!(told(&store, "b", 13), Vec::<String>::new());
    // Its own write wakes nobody, so the watch goes on.
    store.run("b", watch(&["deploy/api"], true), 5);
    store.one("b", named("deploy/api", "mine"), 6);
    store.one("a", named("deploy/api", "theirs"), 7);
    assert_eq!(told(&store, "b", 16), ["deploy/api"]);
    // The latest watch of a name says how long: a plain one keeps it.
    store.run("b", watch(&["release/**"], true), 8);
    store.run("b", watch(&["release/**"], false), 9);
    store.one("a", named("release/web", "cut"), 10);
    store.one("a", named("release/api", "cut"), 11);
    assert_eq!(told(&store, "b", 20), ["release/api"]);
    assert!(store.once.is_empty());
    // Unwatching a name watched once forgets it was.
    store.run("b", watch(&["build/**"], true), 12);
    store.run("b", unwatch(&["build/**"]), 13);
    assert!(store.once.is_empty());
}

/// What a client's next watch sends once the session was told of `heard`.
fn rearm(keys: &[&str], heard: &[&str]) -> Operation {
    Operation::Subscribe {
        keys: keys.iter().map(|key| (*key).into()).collect(),
        heard: heard.iter().map(|key| (*key).into()).collect(),
        read: Default::default(),
        once: false,
    }
}

#[test]
fn a_heard_key_is_no_longer_watched_unless_named_again() {
    let mut store = Store::default();
    store.run("b", watch(&[KEY, "checks/**", "release/web"], false), 1);
    store.one("a", named("checks/unit", "running"), 2);
    // Until the client says what it told, no change is missed.
    store.one("a", named("checks/unit", "passed"), 3);
    assert_eq!(told(&store, "b", 11), ["checks/unit"]);
    // The pattern that covered it goes; what it hasn't heard stays.
    store.run("b", rearm(&[], &["checks/unit"]), 4);
    store.one("a", named("checks/unit", "failed"), 5);
    store.one("a", named(KEY, "ready"), 6);
    assert_eq!(told(&store, "b", 13), [KEY]);
    // Named again, it waits for the next change, not the one it heard.
    store.one("a", named(KEY, "failed"), 7);
    store.run("b", rearm(&[KEY], &[KEY]), 8);
    assert_eq!(told(&store, "b", 16), [KEY]);
    assert_eq!(told(&store, "b", 17), Vec::<String>::new());
    store.one("a", named(KEY, "ready"), 9);
    assert_eq!(told(&store, "b", 18), [KEY]);
    // Naming a key it heard under another name repeats nothing.
    store.run("b", rearm(&["deploy/*"], &[KEY]), 10);
    assert_eq!(told(&store, "b", 19), Vec::<String>::new());
    // With nothing left to end, a watch that names no key changes nothing.
    store.run("b", rearm(&[], &[KEY, "release/web"]), 10);
    assert!(!store.subscriptions.contains_key(&SessionId("b".into())));
    let position = store.position();
    store.run("b", rearm(&[], &[KEY]), 10);
    assert_eq!(store.position(), position);
    // A change it was never told is said when it watches again.
    store.run("b", rearm(&["checks/*"], &[]), 11);
    assert_eq!(told(&store, "b", 19), ["checks/unit"]);
}

#[test]
fn a_first_watch_says_what_a_key_holds_unless_the_session_read_it() {
    let mut store = Store::default();
    store.one("a", named(KEY, "running"), 1);
    store.one("a", named("checks/unit", "passed"), 2);
    let watch = |version| Operation::Subscribe {
        keys: vec![KEY.into(), "checks/*".into()],
        heard: vec![],
        read: [(KEY.into(), version)].into(),
        once: false,
    };
    store.run("b", watch(1), 3);
    assert_eq!(told(&store, "b", 0), ["checks/unit"]);
    assert!(store.notices(&id("b"), 0)[0].standing);
    // It hears the next change, as one.
    store.one("a", named(KEY, "ready"), 4);
    assert_eq!(told(&store, "b", 13), [KEY]);
    assert!(!store.notices(&id("b"), 13)[0].standing);
    // One made between the read and the watch is still told.
    store.run("c", watch(1), 5);
    assert_eq!(told(&store, "c", 0), ["checks/unit", KEY]);
}

const READY: &str = "release/ready";

fn check(key: &str, value: &str, commit: &str) -> Operation {
    Operation::Set {
        key: key.into(),
        value: value.into(),
        commit: Some(commit.repeat(40)),
        detail: None,
        link: None,
        if_version: None,
    }
}

fn rule(all: &[&str]) -> Operation {
    Operation::Rule {
        key: READY.into(),
        all: all.iter().map(|key| (*key).into()).collect(),
        is: "passed".into(),
    }
}

/// A store whose rule is true: every check and the deploy passed for `a`.
fn ready() -> Store {
    let mut store = Store::default();
    store.run("b", subscribe(READY), 1);
    store.one("a", rule(&["checks/**", "deploy/web"]), 2);
    store.one("a", check("checks/unit", "passed", "a"), 4);
    store.one("a", check("checks/e2e", "passed", "a"), 5);
    store.one("a", check("deploy/web", "passed", "a"), 6);
    store
}

fn answer(store: &Store) -> (Option<serde_json::Value>, u64) {
    let record = store.status(READY).remove(0);
    (record.value, record.version)
}

#[test]
fn a_rule_is_true_once_every_input_holds_the_value_for_one_commit() {
    let mut store = Store::default();
    // Nothing is set yet, so the answer starts as false.
    let made = store.one("a", rule(&["checks/**", "deploy/web"]), 2);
    assert_eq!(
        (made.value, made.source.kind),
        (Some(false.into()), Writer::Service)
    );
    assert_eq!(
        made.detail.as_deref(),
        Some("True while checks/**, deploy/web are all passed for the same commit.")
    );
    assert_eq!(
        store.rejected("a", check(READY, "passed", "a"), 3),
        "a rule sets this key"
    );
    let mut store = ready();
    let record = store.status(READY).remove(0);
    assert_eq!((record.value, record.version), (Some(true.into()), 2));
    assert_eq!(record.commit, Some("a".repeat(40)));
    // The watcher is told once. The session whose set flipped it is not.
    assert_eq!(store.notices(&id("b"), 12).len(), 1);
    assert_eq!(store.notices(&id("a"), 12).len(), 0);
    store.restore();
    assert_eq!(answer(&store), (Some(true.into()), 2));
}

#[test]
fn a_rule_turns_false_on_any_disagreement_and_is_removed_with_its_key() {
    let mut store = ready();
    // Another commit or another value makes it false.
    store.one("a", check("checks/unit", "passed", "b"), 7);
    assert_eq!(answer(&store), (Some(false.into()), 3));
    store.one("a", check("checks/unit", "passed", "a"), 8);
    store.one("a", check("checks/e2e", "failed", "a"), 9);
    assert_eq!(answer(&store), (Some(false.into()), 5));
    // An unchanged answer is not published again.
    store.one("a", check("checks/e2e", "running", "a"), 10);
    assert_eq!(answer(&store), (Some(false.into()), 5));
    // Removing the rule clears the key, and it can be set by hand again.
    assert_eq!(store.one("a", rule(&[]), 11).value, None);
    assert_eq!(store.rejected("a", rule(&[]), 12), "no rule for this key");
    store.one("a", check(READY, "passed", "a"), 13);
    for all in [&["release/**"][..], &[READY], &["deploy/"], &["bad key"]] {
        store.rejected("a", rule(all), 14);
    }
}

#[test]
fn sessions_are_keys_that_say_where_they_overlap_and_clear_when_they_end() {
    let mut store = Store::default();
    let mut active = active();
    active.get_mut(&id("b")).unwrap().session_name = Some("Login".into());
    active.get_mut(&id("c")).unwrap().session_name = Some("login".into());
    store.run("d", subscribe("substate/sessions/**"), 1);
    store.reflect_sessions(&context(2, &active));
    let login = store.status("substate/sessions/login").remove(0);
    assert_eq!(login.source.id, "substate");
    let value = login.value.unwrap();
    assert_eq!(value["id"], "b");
    assert!(value.get("state").is_none());
    assert_eq!(
        value["overlaps"],
        serde_json::json!([{"path": "src/a", "with": ["a"]}])
    );
    // The same name on another computer gets a suffix. No overlap, no entry.
    let second = store
        .status("substate/sessions/login-2")
        .remove(0)
        .value
        .unwrap();
    assert_eq!(
        (&second["id"], &second["overlaps"]),
        (&"c".into(), &serde_json::json!([]))
    );
    // Nothing changed, so nothing is published and nobody is told again.
    store.reflect_sessions(&context(3, &active));
    assert_eq!(
        (store.position(), store.notices(&id("d"), 11).len()),
        (12, 5)
    );
    // Sessions in one checkout report the same edits, which is no overlap.
    let mut together = active.clone();
    for name in ["a", "b"] {
        together.get_mut(&id(name)).unwrap().checkout = Some("c".repeat(32));
    }
    let shared = &sessions::project(&together)["login"].value["overlaps"];
    assert_eq!(*shared, serde_json::json!([]));
    // A session that ends is cleared, and the one it met no longer overlaps.
    active.remove(&id("a"));
    store.reflect_sessions(&context(4, &active));
    assert_eq!(store.status("substate/sessions/a")[0].value, None);
    let after = store.status("substate/sessions/login").remove(0);
    assert_eq!(after.value.unwrap()["overlaps"], serde_json::json!([]));
    assert_eq!(
        store.rejected("a", check("substate/sessions/a", "x", "a"), 5),
        "reserved key"
    );
}

#[test]
fn a_read_ending_in_a_slash_lists_every_key_under_it() {
    let mut store = Store::default();
    store.one("a", set("ready", None), 1);
    store.reflect_sessions(&context(2, &active()));
    let listed = |store: &mut Store, key: &str| -> Vec<String> {
        store
            .run("a", state(key), 3)
            .into_iter()
            .map(|r| r.key)
            .collect()
    };
    assert_eq!(listed(&mut store, "deploy/**"), [KEY]);
    let sessions = listed(&mut store, "substate/sessions/**");
    assert_eq!(sessions.len(), 5);
    assert!(listed(&mut store, "nothing/**").is_empty());
    assert_eq!(store.run("a", Operation::State { key: None }, 3).len(), 1);
}

#[test]
fn news_of_a_branch_finds_its_session_after_it_moved_on_and_none_of_two() {
    use substate_protocol::keys::About;
    let review = |link: &str, about| {
        let built_in = BuiltIn {
            value: "changes requested".into(),
            link: Some(link.into()),
            about: Some(about),
            ..Default::default()
        };
        BTreeMap::from([("topic/casey".to_owned(), built_in)])
    };
    let mut sessions = active();
    let on = |work: &mut WorkingSet| work.branch = Some("topic".into());
    on(sessions.get_mut(&id("a")).unwrap());
    let mut store = Store::default();
    let mut tell = |at, link: &str, about, sessions: &BTreeMap<SessionId, WorkingSet>| {
        let ctx = Context {
            now: at,
            position: at,
            active: sessions,
        };
        store.reflect("reviews", review(link, about), &ctx);
        let kinds = store.notices(&id("a"), at - 1);
        kinds.into_iter().map(|n| n.kind).collect::<Vec<_>>()
    };
    let wake = || About::Branch("topic".into());
    assert_eq!(tell(1, "one", wake(), &sessions), [Kind::Changed]);
    // The same review again is no news. The next one by the same person is.
    assert_eq!(tell(2, "one", wake(), &sessions), []);
    assert_eq!(tell(3, "two", wake(), &sessions), [Kind::Changed]);
    let note = About::Note("topic".into());
    assert_eq!(tell(4, "three", note, &sessions), [Kind::Noted]);
    on(sessions.get_mut(&id("b")).unwrap());
    assert_eq!(tell(5, "four", wake(), &sessions), []);
}

#[test]
fn a_result_finds_a_session_whose_host_is_not_github() {
    use substate_protocol::keys::About;
    let (tip, base) = ("a".repeat(40), "b".repeat(40));
    let mut sessions = active();
    let work = sessions.get_mut(&id("a")).unwrap();
    work.git = None;
    work.branch = Some("topic".into());
    work.base = base.clone();
    let at = |commit: &str| About::Head("topic".into(), commit.into());
    let found = |about, sessions: &BTreeMap<_, _>| {
        crate::routing::reached(&about, sessions).map(|id: &SessionId| id.0.clone())
    };
    assert_eq!(found(at(&base), &sessions).as_deref(), Some("a"));
    sessions.get_mut(&id("a")).unwrap().commits = vec![tip.clone(), "c".repeat(40)];
    assert_eq!(found(at(&tip), &sessions).as_deref(), Some("a"));
    assert_eq!(found(at(&base), &sessions), None);
}

#[test]
fn reflecting_a_family_clears_only_what_substate_wrote() {
    let built = |value: Json| BuiltIn {
        value,
        ..Default::default()
    };
    let mut store = Store::default();
    let sessions = active();
    // A role key from before 0.5.0, which Substate wrote itself.
    let old = BTreeMap::from([("old".to_owned(), built(serde_json::json!({"key": "a"})))]);
    store.reflect("roles", old, &context(1, &sessions));
    let mut role = set("ready", None);
    if let Operation::Set { key, value, .. } = &mut role {
        *key = "substate/roles/fixer".into();
        *value = serde_json::json!({"key": "substate/health/main", "is": "red"});
    }
    store.one("a", role, 2);
    let work = BTreeMap::from([(
        "fixer/work".to_owned(),
        built(serde_json::json!({"work": []})),
    )]);
    store.reflect("roles", work, &context(3, &sessions));
    let held = |store: &mut Store, key: &str| store.one("a", state(key), 4).value;
    assert_eq!(held(&mut store, "substate/roles/old"), None);
    assert!(held(&mut store, "substate/roles/fixer").is_some());
    assert!(held(&mut store, "substate/roles/fixer/work").is_some());
}

fn report(value: &str) -> Reported {
    Reported {
        value: value.into(),
        ..Reported::default()
    }
}

fn scopes(scopes: &[&str]) -> Vec<String> {
    scopes.iter().map(|&scope| scope.to_owned()).collect()
}

fn set_key(key: &str, value: &str) -> Operation {
    let mut op = set(value, None);
    if let Operation::Set { key: k, .. } = &mut op {
        *k = key.into();
    }
    op
}

#[test]
fn a_source_takes_the_keys_its_grant_names() {
    let sessions = active();
    let mut store = Store::default();
    store.one("a", set_key("issue/linear/1", "mine"), 1);
    store.one("a", set_key("issue/linear/2", "stale"), 1);
    store.one("a", set_key("issue/other", "kept"), 1);
    store.run("a", rule_at("issue/linear/ready"), 1);
    let current = BTreeMap::from([("issue/linear/1".to_owned(), report("started"))]);
    store.reflect_source(
        "linear",
        &scopes(&["issue/linear/**"]),
        current,
        &context(2, &sessions),
    );
    let one = store.one("a", state("issue/linear/1"), 3);
    assert_eq!(one.value, Some("started".into()));
    assert_eq!(
        (one.source.kind, one.source.id.as_str()),
        (Writer::Source, "linear")
    );
    // What it doesn't report is cleared, and a rule there stops.
    assert_eq!(store.one("a", state("issue/linear/2"), 3).value, None);
    assert!(!store.rules.contains_key("issue/linear/ready"));
    assert_eq!(
        store.one("a", state("issue/other"), 3).value,
        Some("kept".into())
    );
    // Only the source sets them now.
    assert_eq!(
        store.rejected("a", set_key("issue/linear/1", "x"), 4),
        SOURCE_SETS
    );
    assert_eq!(
        store.rejected("a", set_key("issue/linear/9", "x"), 4),
        SOURCE_SETS
    );
    assert_eq!(
        store.rejected("a", rule_at("issue/linear/9"), 4),
        SOURCE_SETS
    );
    store.one("a", set_key("issue/other", "free"), 4);
    // A source that is gone gives its keys up, cleared.
    store.reflect_source("linear", &[], BTreeMap::new(), &context(5, &sessions));
    assert_eq!(store.one("a", state("issue/linear/1"), 6).value, None);
    store.one("a", set_key("issue/linear/1", "free"), 6);
}

#[test]
fn a_source_owns_its_scope_before_it_reports() {
    let sessions = active();
    let mut store = Store::default();
    store.one("a", set_key("issue/1", "mine"), 1);
    store.reflect_source(
        "linear",
        &scopes(&["issue/**"]),
        BTreeMap::new(),
        &context(2, &sessions),
    );
    assert_eq!(store.position(), context(2, &sessions).position);
    assert_eq!(store.one("a", state("issue/1"), 3).value, None);
    assert_eq!(store.rejected("a", set_key("issue/2", "x"), 3), SOURCE_SETS);
}

#[test]
fn a_report_that_changes_nothing_wakes_no_one() {
    let sessions = active();
    let mut store = Store::default();
    store.run("b", subscribe("issue/**"), 1);
    let current = || BTreeMap::from([("issue/1".to_owned(), report("open"))]);
    let issue = scopes(&["issue/**"]);
    store.reflect_source("linear", &issue, current(), &context(2, &sessions));
    let at = store.one("a", state("issue/1"), 3).version;
    store.reflect_source("linear", &issue, current(), &context(4, &sessions));
    assert_eq!(store.one("a", state("issue/1"), 5).version, at);
}

#[test]
fn a_source_owns_every_key_its_scope_lists() {
    let sessions = active();
    let mut store = Store::default();
    store.one("a", set_key("master", "ok"), 1);
    store.one("a", set_key("landings", "held"), 1);
    let landed = Reported {
        value: "landed".into(),
        commit: Some("a".repeat(40)),
        detail: Some("Fix the parser".into()),
        link: Some("https://ci.example/builds/7".into()),
        about: None,
    };
    let current = BTreeMap::from([
        ("land/topic".to_owned(), landed),
        ("master".to_owned(), report("ok")),
    ]);
    let ci = scopes(&["land/**", "master"]);
    let landings = store.reflect_source("ci", &ci, current.clone(), &context(2, &sessions));
    assert_eq!(landings, [("topic".to_owned(), "a".repeat(40))]);
    // A landing it already reported isn't reported again.
    assert!(
        store
            .reflect_source("ci", &ci, current, &context(3, &sessions))
            .is_empty()
    );
    let land = store.one("a", state("land/topic"), 3);
    assert_eq!(
        (land.detail.as_deref(), land.link.as_deref()),
        (Some("Fix the parser"), Some("https://ci.example/builds/7"))
    );
    assert_eq!(
        store.one("a", state("master"), 3).source.kind,
        Writer::Source
    );
    assert_eq!(
        store.rejected("a", set_key("land/other", "x"), 3),
        SOURCE_SETS
    );
    // A key the scope doesn't list stays the sessions'.
    store.one("a", set_key("landings", "free"), 3);
    // Dropping one entry gives up its keys and keeps the rest.
    let current = BTreeMap::from([("master".to_owned(), report("ok"))]);
    store.reflect_source("ci", &scopes(&["master"]), current, &context(4, &sessions));
    assert_eq!(store.one("a", state("land/topic"), 5).value, None);
    store.one("a", set_key("land/topic", "mine"), 5);
    assert_eq!(store.rejected("a", set_key("master", "x"), 5), SOURCE_SETS);
}

fn rule_at(key: &str) -> Operation {
    let mut op = rule(&["deploy/*"]);
    if let Operation::Rule { key: k, .. } = &mut op {
        *k = key.into();
    }
    op
}

fn tell(to: &str, text: &str) -> Operation {
    Operation::Tell {
        to: to.into(),
        text: text.into(),
    }
}

#[test]
fn a_session_tells_another_one_line_that_wakes_it_once() {
    let mut store = Store::default();
    let record = store.one("a", tell("b", "I push the shared type first"), 1);
    assert_eq!(
        (record.key.as_str(), record.status.as_str()),
        ("substate/sessions/b/messages", "message")
    );
    // Only b hears it, and once: past its cursor, nothing is left.
    let heard = store.notices(&id("b"), 0);
    let line = Message {
        position: 11,
        from: "a".into(),
        branch: None,
        text: "I push the shared type first".into(),
    };
    assert_eq!(
        (heard.len(), heard[0].kind, &heard[0].messages),
        (1, Kind::Changed, &vec![line])
    );
    assert!(heard[0].told.is_empty());
    assert!(store.notices(&id("b"), 11).is_empty());
    assert!(store.notices(&id("a"), 0).is_empty());
    // A second line keeps the first, and b hears only the new one.
    store.run("c", tell("b", "Done with src/ab"), 2);
    store.restore();
    let from: Vec<_> = store.notices(&id("b"), 11)[0]
        .messages
        .iter()
        .map(|m| m.from.clone())
        .collect();
    assert_eq!(from, ["c"]);
    for (to, text, reason) in [
        ("zz", "hello", "no active session has that name"),
        ("a", "hello", "a session cannot tell itself"),
        (
            "b",
            "two\nlines",
            "a message is one line of up to 400 characters",
        ),
    ] {
        assert_eq!(store.rejected("a", tell(to, text), 3), reason);
    }
}

/// A deploy as CI reports it, at a commit of forty `digit`s.
fn rollout(key: &str, status: &str, digit: &str) -> Operation {
    Operation::Set {
        key: key.into(),
        value: serde_json::json!({"status": status, "environment": "production", "attempt": 1}),
        commit: Some(digit.repeat(40)),
        detail: None,
        link: None,
        if_version: None,
    }
}

fn land(branch: &str, digit: &str) -> Operation {
    let Operation::Set { key, .. } = named(&format!("land/{branch}"), "") else {
        unreachable!()
    };
    Operation::Set {
        key,
        value: "landed".into(),
        commit: Some(digit.repeat(40)),
        detail: None,
        link: None,
        if_version: None,
    }
}

/// What a session's client judges its newest deploy notice by.
fn judged(store: &Store, name: &str) -> Option<Deploy> {
    let notices = store.notices(&id(name), 0);
    let notice = notices.iter().rfind(|n| n.key == KEY).expect("a deploy");
    notice.deploy.clone()
}

#[test]
fn a_deploy_carries_what_the_session_landed_to_judge_it_by() {
    let mut on_branch = active();
    on_branch.get_mut(&id("b")).unwrap().branch = Some("Fix/Login".into());
    on_branch.get_mut(&id("e")).unwrap().files.clear();
    let mut store = Store::default();
    let run = |store: &mut Store, name: &str, op, now| {
        let ctx = context(now, &on_branch);
        store.apply(&id(name), op, &ctx).unwrap();
        store.reflect_sessions(&ctx);
    };
    for (name, now) in [("b", 1), ("c", 2), ("d", 3), ("e", 4)] {
        run(&mut store, name, watch(&[KEY], false), now);
    }
    // Until CI reports landings, nobody's own work is known: all wake.
    run(&mut store, "a", rollout(KEY, "deployed", "1"), 5);
    assert_eq!(judged(&store, "b"), None);
    // c moved on to another branch, but watches the landing by name.
    run(&mut store, "c", watch(&["land/fix/login"], false), 6);
    run(&mut store, "a", land("fix/login", "2"), 7);
    run(&mut store, "a", rollout(KEY, "failed", "2"), 8);
    store.restore();
    let own = Some(Deploy {
        live: false,
        landed: vec!["2".repeat(40)],
    });
    assert_eq!(judged(&store, "b"), own);
    assert_eq!(judged(&store, "c"), own);
    // d has work still to land. e has none: it is there for the deploys.
    let none = Deploy {
        live: false,
        landed: vec![],
    };
    assert_eq!(judged(&store, "d"), Some(none));
    assert_eq!(judged(&store, "e"), None);
    // A watch of every key hears every deploy.
    run(&mut store, "d", watch(&["**"], false), 9);
    assert_eq!(judged(&store, "d"), None);
    // A value that is no rollout is an ordinary key.
    run(&mut store, "a", named(KEY, "deployed"), 10);
    assert_eq!(judged(&store, "b"), None);
    run(&mut store, "b", Operation::End, 11);
    assert!(!store.landed.contains_key(&id("b")));
}

/// How the deploy reaches `b`.
fn deploy_kind(store: &Store) -> Kind {
    let notices = store.notices(&id("b"), 0);
    notices
        .iter()
        .find(|n| n.key == KEY)
        .expect("a deploy")
        .kind
}

/// A store where `b` is on `fix`, whose first landing is deployed.
fn landed_once() -> (Store, impl Fn(&mut Store, &str, Operation, u64)) {
    let mut on_branch = active();
    on_branch.get_mut(&id("b")).unwrap().branch = Some("fix".into());
    let run = move |store: &mut Store, name: &str, op, now| {
        store
            .apply(&id(name), op, &context(now, &on_branch))
            .unwrap();
    };
    let mut store = Store::default();
    run(&mut store, "a", land("fix", "1"), 1);
    run(&mut store, "a", rollout(KEY, "deployed", "1"), 2);
    (store, run)
}

#[test]
fn a_deploy_from_before_the_newest_landing_waits_for_a_wake() {
    let (mut store, run) = landed_once();
    let mut newer = store.clone();
    run(&mut store, "b", watch(&[KEY], false), 3);
    assert_eq!(deploy_kind(&store), Kind::Changed);
    run(&mut newer, "a", land("fix", "2"), 3);
    run(&mut newer, "b", watch(&[KEY], false), 4);
    assert_eq!(deploy_kind(&newer), Kind::Noted);
    // One since may never carry the landing, if it didn't change the service.
    run(&mut newer, "a", rollout(KEY, "deployed", "1"), 5);
    assert_eq!(deploy_kind(&newer), Kind::Changed);
}

#[test]
fn a_deploy_waits_while_the_session_awaits_its_own_landing() {
    let (mut store, run) = landed_once();
    run(&mut store, "a", named("land/fix", "queued"), 3);
    // Another's branch says nothing of when b's work is out.
    run(&mut store, "b", watch(&[KEY, "land/other"], false), 4);
    run(&mut store, "a", rollout(KEY, "deployed", "1"), 5);
    assert_eq!(deploy_kind(&store), Kind::Changed);
    run(&mut store, "b", watch(&["land/fix"], false), 6);
    run(&mut store, "a", rollout(KEY, "deployed", "1"), 7);
    assert_eq!(deploy_kind(&store), Kind::Noted);
    run(&mut store, "a", land("fix", "2"), 8);
    run(&mut store, "a", rollout(KEY, "failed", "2"), 9);
    assert_eq!(deploy_kind(&store), Kind::Changed);
}

#[test]
fn a_deploy_that_may_be_held_does_not_end_a_watch_once() {
    let mut store = Store::default();
    store.run("a", land("other", "1"), 1);
    store.run("b", watch(&[KEY], true), 2);
    store.run("a", rollout(KEY, "deployed", "2"), 3);
    store.run("a", rollout(KEY, "deployed", "3"), 4);
    assert_eq!(told(&store, "b", 13), [KEY]);
}

#[test]
fn a_landing_under_way_wakes_no_one_until_it_ends() {
    for under_way in ["running", "try-running"] {
        for once in [false, true] {
            let mut store = Store::default();
            store.run("b", watch(&["land/fix"], once), 1);
            store.run("a", named("land/fix", under_way), 2);
            // Nor is one who starts to watch meanwhile told.
            store.run("c", watch(&["land/fix"], once), 3);
            assert!(store.notices(&id("b"), 0).is_empty());
            assert!(store.notices(&id("c"), 0).is_empty());
            store.run("a", land("fix", "1"), 4);
            assert_eq!(told(&store, "b", 0), ["land/fix"]);
            assert_eq!(told(&store, "c", 0), ["land/fix"]);
        }
    }
    // Any other key's value is a change like the rest.
    let mut store = Store::default();
    store.run("b", watch(&["test/login"], false), 1);
    store.run("a", named("test/login", "running"), 2);
    assert_eq!(told(&store, "b", 0), ["test/login"]);
}

#[test]
fn a_session_hears_with_its_landing_that_it_watches_no_deploy() {
    let (store, run) = landed_once();
    let unwatched = |watching: &str, name: &str| {
        let mut store = store.clone();
        run(&mut store, name, watch(&["land/fix", watching], false), 3);
        run(&mut store, "a", land("fix", "2"), 4);
        let notices = store.notices(&id(name), 0);
        let landing = notices.iter().find(|n| n.key == "land/fix").unwrap();
        landing.no_deploy
    };
    assert!(unwatched("checks/**", "b"));
    assert!(!unwatched("deploy/*", "b"));
    // Nor is there one to watch where none is reported.
    let mut bare = Store::default();
    run(&mut bare, "b", watch(&["land/fix"], false), 1);
    run(&mut bare, "a", land("fix", "1"), 2);
    assert!(!bare.notices(&id("b"), 0)[0].no_deploy);
}

#[test]
fn a_key_cleared_long_ago_is_forgotten_unless_people_set_it() {
    let entry = |value: Json, at: u64| {
        serde_json::json!({
            "value": {"Custom": {"value": value, "detail": null, "link": null}},
            "version": 2, "position": 1, "changed": ["a"],
            "source": {"kind": "service", "id": BUILT_IN_SOURCE, "at": at},
        })
    };
    let mut store: Store = serde_json::from_value(serde_json::json!({
        "entries": {
            "ci/new": entry(Json::Null, 11),
            "ci/old": entry(Json::Null, 10),
            "ci/passed": entry("passed".into(), 1),
            "deploy/web": entry(Json::Null, 1),
            "substate/heads/gone": entry(Json::Null, 1),
            "substate/heads/main": entry("abc".into(), 1),
            "substate/roles/fixer": entry(Json::Null, 1),
            "substate/roles/fixer/work": entry(Json::Null, 1),
        },
        "owners": {"ci/**": "ci"},
        "subscriptions": {},
        "position": 1,
    }))
    .unwrap();
    store.forget(10);
    let left: Vec<_> = store.statuses().map(|record| record.key).collect();
    let kept = [
        "ci/new",
        "ci/passed",
        "deploy/web",
        "substate/heads/main",
        "substate/roles/fixer",
    ];
    assert_eq!(left, kept);
}
