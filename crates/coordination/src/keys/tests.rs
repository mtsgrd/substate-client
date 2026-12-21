use super::*;
use substate_protocol::ReportId;

const KEY: &str = "deploy/web";
const LEASE: &str = "lease/build";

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
                insertions: Default::default(),
                cherry_picks: Default::default(),
                bases: BTreeMap::new(),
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
        paths: vec!["src/a".into()],
        if_version: version,
    }
}

fn subscribe(key: &str) -> Operation {
    Operation::Subscribe {
        keys: vec![key.into()],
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
    // b edits a path the key names; a key's paths are data and wake no one.
    assert!(store.events("b").is_empty());
    assert!(store.events("a").is_empty());
    assert!(store.events("c").is_empty());
    store.rejected("a", set("ready", Some(1)), 4);
    store.restore();
    assert_eq!(store.one("b", state(KEY), 5), updated);
}

#[test]
fn webhook_commits_survive_history_and_omission_clears_the_current_value() {
    let mut store = Store::default();
    let active = active();
    let commit = "2170fdeb".repeat(5);
    let op = set_at("ready", None, Some(commit.clone()));
    let response = store
        .webhook("deploy", op, None, &context(1, &active))
        .unwrap();
    let history = store.run("a", Operation::State { key: None }, 2);
    assert_eq!(response, history);
    let saved = serde_json::to_string(&history).unwrap();
    let cleared = store.one("a", set("ready", Some(1)), 3);
    assert_eq!((cleared.version, cleared.commit.as_deref()), (2, None));
    // Nobody watches the key, and its paths pick no one.
    assert!(store.events("b").is_empty());
    store.restore();
    assert_eq!(store.one("b", state(KEY), 4), cleared);
    let prior: Vec<Record> = serde_json::from_str(&saved).unwrap();
    assert_eq!(prior[0].commit, Some(commit));
    assert_eq!(prior[0].source.kind, Writer::Webhook);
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
fn exact_paths_and_subscriptions_coalesce_without_own_echoes() {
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

#[test]
fn webhook_cannot_set_a_reserved_key_or_impersonate_a_session() {
    let mut store = Store::default();
    let active = active();
    let ctx = context(5, &active);
    let mut reserved = set("passed", None);
    if let Operation::Set { key, .. } = &mut reserved {
        *key = "substate/health/main".into();
    }
    assert!(store.webhook("a", reserved, None, &ctx).is_err());
    assert_eq!(store.position(), 0);
    let result = store
        .webhook("a", set("passed", Some(0)), None, &ctx)
        .unwrap();
    assert_eq!(
        result[0].source,
        Source {
            kind: Writer::Webhook,
            id: "a".into(),
            at: 5
        }
    );
    assert!(store.events("a").is_empty());
    assert!(
        store
            .webhook("a", set("stale", Some(0)), None, &context(6, &active))
            .is_err()
    );
    assert_eq!(store.position(), 15);
}

fn json(value: serde_json::Value, version: Option<u64>) -> Operation {
    Operation::Set {
        key: KEY.into(),
        value,
        commit: None,
        detail: None,
        link: None,
        paths: vec![],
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
fn stores_saved_with_a_status_word_read_as_that_string() {
    let mut store = Store::default();
    let original = store.one("a", set("running", None), 1);
    let mut saved = serde_json::to_value(store).unwrap();
    let custom = saved["entries"][KEY]["value"]["Custom"]
        .as_object_mut()
        .unwrap();
    let word = custom.remove("value").unwrap();
    custom.insert("status".into(), word);
    let mut restored: Store = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.one("b", state(KEY), 2), original);
}

#[test]
fn a_webhook_status_wakes_only_the_one_session_it_was_built_from() {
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
        store
            .webhook("ci", set("landed", None), built, &context(1, active))
            .unwrap();
        (store.events("d"), store.events("e"))
    };
    let built = Some(("fix-login", head.as_str()));
    let mut active = active();
    on(&mut active, "d", &head);
    assert_eq!(woken(&active, built), (vec![(11, Kind::Changed)], vec![]));
    // Without the sender's branch and commit nobody is told unasked.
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
        paths: vec![],
        if_version: None,
    };
    store.one("a", named(KEY, "ready"), 1);
    store.one("a", named("deployed", "no"), 2);
    let watch = |keys: &[&str]| Operation::Subscribe {
        keys: keys.iter().map(|key| (*key).into()).collect(),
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

const READY: &str = "release/ready";

fn check(key: &str, value: &str, commit: &str) -> Operation {
    Operation::Set {
        key: key.into(),
        value: value.into(),
        commit: Some(commit.repeat(40)),
        detail: None,
        link: None,
        paths: vec![],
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
fn a_reservation_stored_before_they_were_removed_stays_stored_and_unread() {
    let old = r#"{"entries":{"lease/build":{"value":{"Lease":{"slots":1,"holders":["a"]}},
        "version":2,"position":3,"source":{"kind":"session","id":"a","at":1},
        "changed":[],"handoffs":{"b":[3,"granted"]}}},"subscriptions":{},"position":3}"#;
    let mut store: Store = serde_json::from_str(old).unwrap();
    assert!(store.status(LEASE).is_empty());
    assert!(store.run("a", Operation::State { key: None }, 5).is_empty());
    assert!(store.notices(&id("b"), 0).is_empty());
    store.run("a", set("ready", None), 7);
    let saved = serde_json::to_string(&store).unwrap();
    assert!(saved.contains(r#""Lease":{"#) && saved.contains(r#""holders":["a"]"#));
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
fn reflecting_a_family_clears_only_what_substate_wrote() {
    let built = |value: Json| BuiltIn {
        value,
        commit: None,
        about: None,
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
