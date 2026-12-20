use super::*;
use substate_protocol::{
    ReportId,
    keys::{DEFAULT_TERM, MAX_OCCUPANCY, MAX_TERM},
};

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
        status: status.into(),
        commit,
        detail: Some("latest result".into()),
        link: Some("https://example.test/1".into()),
        paths: vec!["src/a".into()],
        if_version: version,
    }
}

fn create(key: &str, slots: Option<u32>) -> Operation {
    Operation::CreateResource {
        key: key.into(),
        slots,
        detail: None,
    }
}

fn resource(slots: Option<u32>) -> Store {
    let mut store = Store::default();
    let setup = Context {
        now: 0,
        position: 1,
        active: &active(),
    };
    store
        .apply(&id("a"), create("build", slots), &setup)
        .unwrap();
    store
}

fn take(wait: bool, term: Option<u64>, slots: Option<u32>) -> Operation {
    Operation::Take {
        key: "build".into(),
        wait,
        term,
        slots,
    }
}

fn release() -> Operation {
    Operation::Release {
        key: "build".into(),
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
    for name in ["b", "d"] {
        let changes = store.notices(&id(name), previous.position);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].position, updated.position);
    }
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
    assert_eq!(store.events("b"), [(13, Kind::Changed)]);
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
                kind: Kind::Changed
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
fn webhook_cannot_operate_leases_or_impersonate_a_session() {
    let mut store = Store::default();
    let active = active();
    let ctx = context(5, &active);
    assert!(
        store
            .webhook("a", create("build", None), None, &ctx)
            .is_err()
    );
    assert!(
        store
            .webhook("a", take(false, None, None), None, &ctx)
            .is_err()
    );
    let mut reserved = set("passed", None);
    if let Operation::Set { key, .. } = &mut reserved {
        *key = LEASE.into();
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
    assert_eq!(store.events("a"), [(15, Kind::Changed)]);
    assert!(
        store
            .webhook("a", set("stale", Some(0)), None, &context(6, &active))
            .is_err()
    );
    assert_eq!(store.position(), 15);
}

#[test]
fn no_take_variant_can_create_a_resource() {
    let mut store = Store::default();
    for wait in [false, true] {
        for slots in [None, Some(2)] {
            for term in [None, Some(5)] {
                let error = store.rejected("a", take(wait, term, slots), 1);
                assert_eq!(error, "unknown resource");
            }
        }
    }
    store.rejected("absent", create("build", None), 2);
    assert!(store.run("a", state(LEASE), 3).is_empty());
    assert!(!store.one("a", set("ready", None), 4).resource_created);
    assert_eq!(store.handoffs(), Handoffs::default());
}

#[test]
fn creating_a_resource_announces_availability_without_reserving() {
    let mut store = Store::default();
    store.run("a", subscribe(LEASE), 0);
    store.run("b", subscribe(LEASE), 1);
    let request = Operation::CreateResource {
        key: "build".into(),
        slots: Some(2),
        detail: Some("Mac runners".into()),
    };
    let created = store.one("a", request.clone(), 2);
    assert_eq!(
        (created.key.as_str(), created.status.as_str()),
        (LEASE, "free")
    );
    assert!(created.resource_created && created.holders.is_empty() && created.queue.is_empty());
    assert_eq!((created.version, created.slots), (1, 2));
    assert_eq!(store.handoffs(), Handoffs::default());
    assert_eq!(store.events("b"), [(12, Kind::Changed)]);
    assert!(store.events("a").is_empty());
    store.restore();
    assert_eq!(store.rejected("b", request, 3), "resource already exists");
    assert_eq!(store.one("b", state(LEASE), 4), created);
    store.run("b", take(false, None, None), 5);
    store.restore();
    let released = store.one("b", release(), 6);
    assert_eq!(released.detail.as_deref(), Some("Mac runners"));
    assert!(released.resource_created);
}

// Serialized before creation existed. Keep the fixture independent of today's encoder.
fn legacy() -> Store {
    serde_json::from_value(serde_json::json!({
        "entries": {"lease/build": {
            "value": {"Lease": {
                "slots": 1,
                "holds": [{"request": {"id": "a", "term": 10}, "since": 0, "renewed": 0}],
                "waiting": [{"id": "b", "term": 5}]
            }},
            "version": 4, "position": 9,
            "source": {"kind": "session", "id": "b", "at": 1},
            "changed": [], "handoffs": {}
        }},
        "subscriptions": {}, "position": 9
    }))
    .unwrap()
}

#[test]
fn exact_status_reads_leave_expired_leases_and_delivery_positions_alone() {
    let mut store = legacy();
    let first = store.one("a", set("running", None), 2);
    let before = serde_json::to_string(&store).unwrap();
    assert_eq!(store.one("a", state(KEY), 11), first);
    assert!(store.run("a", state("missing"), 11).is_empty());
    assert_eq!(serde_json::to_string(&store).unwrap(), before);
    assert_eq!(store.one("a", state(LEASE), 12).holders, [id("b")]);
}

#[test]
fn legacy_holders_and_waiters_can_finish_but_no_one_can_join() {
    let mut store = legacy();
    let renewed = store.one("a", Operation::Renew, 5);
    assert!(!renewed.resource_created);
    assert_eq!(
        (renewed.holders, renewed.queue),
        (vec![id("a")], vec![id("b")])
    );
    store.restore();
    for name in ["a", "b", "c"] {
        let reason = store.rejected(name, take(true, None, Some(1)), 6);
        assert_eq!(reason, "unknown resource");
    }
    assert_eq!(store.rejected("c", create("build", None), 11), "lease busy");
    let grant = store.one("a", release(), 12);
    assert_eq!(grant.holders, [id("b")]);
    assert_eq!(store.events("b"), [(22, Kind::Granted)]);
    let idle = store.one("b", release(), 13);
    assert!(!idle.resource_created);
    assert_eq!(
        store.rejected("c", take(false, None, None), 14),
        "unknown resource"
    );
    let created = store.one("c", create("build", Some(3)), 15);
    assert_eq!((created.version, created.slots), (idle.version + 1, 3));
    assert_eq!(
        store.one("a", take(false, None, None), 16).holders,
        [id("a")]
    );
}

#[test]
fn creation_respects_legacy_waiters_and_can_replace_an_expired_hold() {
    let mut store = legacy();
    assert_eq!(store.rejected("c", create("build", None), 10), "lease busy");
    let granted = store.one("b", state(LEASE), 11);
    assert_eq!(granted.holders, [id("b")]);
    let created = store.one("c", create("build", None), 16);
    assert!(created.resource_created && created.holders.is_empty());
    assert_eq!((created.version, created.slots), (granted.version + 1, 1));
    assert_eq!(store.events("b"), [(26, Kind::Lost)]);
    store.restore();
    store.rejected("c", create("build", Some(2)), 17);
}

fn restored_multi_slot() -> Store {
    let mut store = resource(Some(2));
    store.run("e", subscribe(LEASE), 0);
    let a = store.one("a", take(false, Some(100), Some(2)), 1);
    assert_eq!((a.slots, a.term, a.holders), (2, 100, vec![id("a")]));
    assert_eq!(store.one("b", take(false, Some(20), None), 2).term, 20);
    store.rejected("c", take(false, None, None), 3);
    store.rejected("c", take(true, None, Some(3)), 4);
    let c = store.one("c", take(true, Some(5), None), 5);
    assert_eq!((c.queue, c.term), (vec![id("c")], 5));
    let d = store.one("d", take(true, None, None), 6);
    assert_eq!((d.queue, d.term), (vec![id("c"), id("d")], DEFAULT_TERM));
    store.restore();
    assert_eq!(store.one("b", state(LEASE), 7).term, 20);
    assert_eq!(store.one("c", state(LEASE), 8).term, 5);
    store
}

fn renewed_multi_slot() -> Store {
    let mut store = restored_multi_slot();
    let renewed = store.one("b", Operation::Renew, 15);
    assert_eq!(
        (renewed.term, renewed.version, renewed.position),
        (20, 5, 16)
    );
    assert_eq!(store.events("e"), [(16, Kind::Changed)]);
    assert!(store.notices(&id("e"), 16).is_empty());
    assert_eq!(store.position(), 25);
    store.restore();
    assert_eq!(store.one("b", state(LEASE), 34).holders, [id("a"), id("b")]);
    store
}

#[test]
fn multi_slot_terms_survive_handoff_renewal_and_restart() {
    let mut store = renewed_multi_slot();
    let grant = store.one("c", state(LEASE), 35);
    assert_eq!(grant.holders, [id("a"), id("c")]);
    assert_eq!(grant.queue, [id("d")]);
    assert_eq!(grant.term, 5);
    assert_eq!(store.events("c"), [(45, Kind::Granted)]);
    assert_eq!(store.events("b"), [(45, Kind::Lost)]);
    assert!(store.events("a").is_empty());
    assert_eq!(store.one("c", Operation::Renew, 39).term, 5);
    store.sweep(&context(44, &active()));
    assert_eq!(store.events("c"), [(54, Kind::Lost)]);
    assert_eq!(store.events("d"), [(54, Kind::Granted)]);
    assert_eq!(store.one("d", state(LEASE), 45).term, DEFAULT_TERM);
}

fn full_queue() -> Store {
    let mut store = resource(None);
    store.rejected("a", release(), 0);
    store.rejected("a", take(false, Some(MAX_TERM + 1), None), 1);
    let held = store.one("a", take(false, None, None), 2);
    assert_eq!((held.term, held.slots), (DEFAULT_TERM, 1));
    assert_eq!(store.one("a", take(false, Some(1), None), 3), held);
    for (time, actor) in [(4, "d"), (5, "c"), (6, "b")] {
        store.run(actor, take(true, None, None), time);
    }
    store
}

#[test]
fn fifo_release_cancel_and_retries_do_not_echo_or_reorder() {
    let mut store = full_queue();
    let retry = store.one("d", take(true, None, None), 7);
    assert_eq!(retry.queue, [id("d"), id("c"), id("b")]);
    assert_eq!(retry.position, 16);
    store.rejected("e", release(), 8);
    assert_eq!(store.one("c", release(), 9).queue, [id("d"), id("b")]);
    let grant = store.one("a", release(), 10);
    assert_eq!(grant.holders, [id("d")]);
    assert_eq!(grant.queue, [id("b")]);
    store.run("e", take(true, None, None), 11);
    assert_eq!(store.events("d"), [(20, Kind::Granted)]);
    for name in ["a", "b", "c", "e"] {
        assert!(store.events(name).is_empty());
    }
    assert_eq!(store.one("d", release(), 12).holders, [id("b")]);
    assert!(store.events("d").is_empty());
    assert_eq!(store.events("b"), [(22, Kind::Granted)]);
}

fn after_absence() -> Store {
    let mut store = resource(Some(2));
    store.run("a", take(false, None, Some(2)), 1);
    for (time, actor) in [(2, "b"), (3, "c"), (4, "d"), (5, "e")] {
        store.run(actor, take(true, None, None), time);
    }
    let mut live = active();
    live.remove(&id("a"));
    live.remove(&id("c"));
    store.sweep(&context(6, &live));
    store.restore();
    let seen = store.one("a", state(LEASE), 7);
    assert_eq!(seen.holders, [id("b"), id("d")]);
    assert_eq!(seen.queue, [id("e")]);
    assert_eq!(seen.source.kind, Writer::Service);
    assert_eq!(store.events("a"), [(16, Kind::Lost)]);
    assert_eq!(store.events("d"), [(16, Kind::Granted)]);
    assert!(store.events("c").is_empty());
    store
}

#[test]
fn away_and_ended_sessions_lose_their_place_and_never_reclaim() {
    let mut store = after_absence();
    assert!(store.run("a", Operation::Renew, 8).is_empty());
    store.run("d", Operation::End, 9);
    assert!(store.events("d").is_empty());
    assert_eq!(store.events("e"), [(19, Kind::Granted)]);
    store.run("d", take(true, None, None), 10);
    store.run("d", Operation::End, 11);
    assert!(store.one("b", release(), 12).queue.is_empty());
    let last = store.one("e", release(), 13);
    assert!(last.holders.is_empty());
    assert_eq!(last.status, "free");
    store.rejected("a", release(), 14);
    store.rejected("absent", take(false, None, None), 15);
}

#[test]
fn renew_never_revives_an_expired_hold_and_reads_never_renew() {
    let mut store = resource(None);
    store.run("a", take(false, Some(5), None), 1);
    store.run("b", take(true, None, None), 2);
    store.run("a", take(false, None, None), 3);
    store.run("a", state(LEASE), 4);
    store.rejected("a", release(), 6);
    assert!(store.run("a", Operation::Renew, 6).is_empty());
    assert_eq!(store.events("a"), [(16, Kind::Lost)]);
    assert_eq!(store.events("b"), [(16, Kind::Granted)]);
    store.sweep(&context(7, &active()));
    assert_eq!(store.position(), 16);
    assert_eq!(store.one("a", state(LEASE), 8).holders, [id("b")]);
}

#[test]
fn renewal_extends_default_term_but_never_continuous_occupancy_under_contention() {
    let mut store = resource(None);
    store.run("a", take(false, None, None), 0);
    store.run("b", take(true, None, None), 1);
    store.run("a", Operation::Renew, DEFAULT_TERM - 1);
    store.restore();
    assert_eq!(
        store.one("a", state(LEASE), MAX_OCCUPANCY - 1).holders,
        [id("a")]
    );
    assert!(store.run("a", Operation::Renew, MAX_OCCUPANCY).is_empty());
    assert_eq!(store.events("a"), [(MAX_OCCUPANCY + 10, Kind::Lost)]);
    assert_eq!(store.events("b"), [(MAX_OCCUPANCY + 10, Kind::Granted)]);
}

#[test]
fn late_contention_displaces_only_one_old_holder_per_waiter() {
    let mut store = resource(Some(2));
    store.run("a", take(false, Some(MAX_TERM), Some(2)), 0);
    store.run("b", take(false, Some(MAX_TERM), None), 1);
    let now = MAX_OCCUPANCY + 10;
    assert_eq!(
        store.one("a", state(LEASE), now).holders,
        [id("a"), id("b")]
    );
    let c = store.one("c", take(true, None, None), now + 1);
    assert_eq!(c.holders, [id("b"), id("c")]);
    assert_eq!(store.events("a"), [(now + 11, Kind::Lost)]);
    assert!(store.events("b").is_empty());
    assert!(store.events("c").is_empty());
    let d = store.one("d", take(true, None, None), now + 2);
    assert_eq!(d.holders, [id("c"), id("d")]);
}

#[test]
fn cancelling_at_the_cap_does_not_evict_an_uncontended_holder() {
    let mut store = resource(None);
    store.run("a", take(false, Some(MAX_TERM), None), 0);
    store.run("b", take(true, None, None), 1);
    let cancel = store.one("b", release(), MAX_OCCUPANCY);
    assert_eq!(cancel.holders, [id("a")]);
    assert!(cancel.queue.is_empty());
    assert!(store.events("a").is_empty());
    assert!(store.events("b").is_empty());
    store.run("a", release(), MAX_OCCUPANCY + 1);
    store.rejected("b", take(false, None, Some(2)), MAX_OCCUPANCY + 2);
}

#[test]
fn one_sweep_can_publish_multiple_grants_at_the_same_position() {
    let mut store = Store::default();
    for (time, key) in [(0, "test"), (3, "build")] {
        store.run("a", create(key, None), time);
        for (actor, wait) in [("a", false), ("b", true)] {
            let op = Operation::Take {
                key: key.into(),
                wait,
                term: Some(5),
                slots: None,
            };
            store.run(actor, op, time + 1 + u64::from(wait));
        }
    }
    store.run("a", set("started", None), 6);
    store.sweep(&context(9, &active()));
    store.restore();
    let pending = store.notices(&id("b"), 0);
    let keys: Vec<_> = pending
        .iter()
        .map(|n| (n.key.as_str(), n.position, n.kind))
        .collect();
    assert_eq!(
        keys,
        [
            (KEY, 16, Kind::Changed),
            (LEASE, 19, Kind::Granted),
            ("lease/test", 19, Kind::Granted)
        ]
    );
    assert_eq!(store.notices(&id("b"), 16), pending[1..]);
    assert!(store.notices(&id("b"), 19).is_empty());
}

#[test]
fn handoffs_distinguish_why_a_lease_changed_hands() {
    let mut store = resource(None);
    let expect = |store: &mut Store, expected: Handoffs| {
        assert_eq!(store.handoffs(), expected);
        // Counts cover one load of the store. They never reach storage.
        store.restore();
        assert_eq!(store.handoffs(), Handoffs::default());
    };
    let none = Handoffs::default();
    store.run("a", take(false, Some(10), None), 0);
    expect(&mut store, Handoffs { granted: 1, ..none });
    store.run("b", take(true, None, None), 1);
    expect(&mut store, none);
    store.sweep(&context(10, &active()));
    expect(
        &mut store,
        Handoffs {
            granted: 1,
            expired: 1,
            ..none
        },
    );
    store.run("b", release(), 11);
    expect(
        &mut store,
        Handoffs {
            released: 1,
            ..none
        },
    );
    store.run("c", take(false, Some(MAX_TERM), None), 12);
    store.restore();
    store.run("d", take(true, Some(MAX_TERM), None), 12 + MAX_OCCUPANCY);
    expect(
        &mut store,
        Handoffs {
            granted: 1,
            displaced: 1,
            ..none
        },
    );
    let mut left = active();
    left.remove(&id("d"));
    store.sweep(&context(13 + MAX_OCCUPANCY, &left));
    expect(
        &mut store,
        Handoffs {
            inactive: 1,
            ..none
        },
    );
}

const APP: &str = "app/editor";

fn get() -> Operation {
    Operation::Get { key: APP.into() }
}

fn put(version: u64) -> Operation {
    Operation::Put {
        key: APP.into(),
        value: serde_json::json!({"ranges": [[10, 40]], "known": true}),
        if_version: Some(version),
    }
}

fn delete(version: u64) -> Operation {
    Operation::Delete {
        key: APP.into(),
        if_version: Some(version),
    }
}

#[test]
fn application_values_do_not_enter_legacy_reads_notices_or_lease_sweeps() {
    let mut store = legacy();
    assert!(store.run("a", get(), 1).is_empty());
    store.run(
        "b",
        Operation::Subscribe {
            keys: vec![APP.into()],
        },
        3,
    );
    let initial = store.one("a", put(0), 11);
    assert_eq!((initial.version, initial.status.as_str()), (1, "present"));
    assert_eq!(store.one("b", get(), 12), initial);
    assert!(store.run("b", state(APP), 13).is_empty());
    assert!(store.events("b").is_empty());
    assert_eq!(store.one("a", state(LEASE), 14).holders, [id("b")]);
    assert_eq!(store.events("b"), [(24, Kind::Granted)]);
}

#[test]
fn application_values_retain_versions_through_delete_and_recreate() {
    let mut store = Store::default();
    assert_eq!(store.rejected("a", delete(0), 2), "no value to delete");
    store.one("a", put(0), 4);
    assert_eq!(store.rejected("b", put(0), 5), STALE);
    assert_eq!(store.rejected("b", delete(0), 6), STALE);
    let tombstone = store.one("b", delete(1), 10);
    assert_eq!(
        (tombstone.version, tombstone.status.as_str()),
        (2, "deleted")
    );
    assert!(tombstone.value.is_none());
    assert_eq!(store.one("a", get(), 11), tombstone);
    assert_eq!(store.rejected("a", put(0), 12), STALE);
    assert_eq!(store.rejected("a", put(1), 13), STALE);
    assert_eq!(store.one("a", put(2), 14).version, 3);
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
