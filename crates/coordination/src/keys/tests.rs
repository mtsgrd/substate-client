//! One store's keys: who sets them, and who is told.
mod deploys;
mod expiry;
mod reflections;
mod watches;

use super::*;
use serde_json::json;
use substate_testkit::keys::{With, landed, rewatch, rule, set, state, tell, unwatch, watch};
use substate_testkit::{Unknown, Work, id, sha, work};

const KEY: &str = "deploy/web";
const NOBODY: [&str; 0] = [];

/// A store and the sessions at work around it. Each step gives the board
/// after it, saved and read back, so a scenario reads as one chain.
#[derive(Clone)]
struct Board {
    store: Store,
    sessions: BTreeMap<SessionId, WorkingSet>,
    /// The step's number: its position, and its time beyond 100.
    step: u64,
    /// How far each session has read what it was told.
    read: BTreeMap<String, u64>,
    /// What the last operation answered.
    answer: Vec<Record>,
}

/// Five sessions, `a` and `b` in one file.
fn board() -> Board {
    let paths = ["src/a", "src/a", "src/ab", "src/d", "src/e"];
    let sessions = ["a", "b", "c", "d", "e"].map(id).into_iter();
    let work = paths.map(|path| work().and(path, Unknown));
    Board {
        store: Store::default(),
        sessions: sessions.zip(work).collect(),
        step: 0,
        read: BTreeMap::new(),
        answer: vec![],
    }
}

impl Board {
    fn context(&self) -> Context<'_> {
        Context {
            now: 100 + self.step,
            position: self.step,
            active: &self.sessions,
        }
    }

    /// Changes the store itself at the next step.
    fn next(mut self, change: impl FnOnce(&mut Store, &Context<'_>)) -> Self {
        self.step += 1;
        let mut store = std::mem::take(&mut self.store);
        change(&mut store, &self.context());
        let saved = serde_json::to_string(&store).unwrap();
        self.store = serde_json::from_str(&saved).unwrap();
        assert_eq!(serde_json::to_string(&self.store).unwrap(), saved);
        self
    }

    fn does(self, name: &str, op: Operation) -> Self {
        let mut answer = vec![];
        let next = self.next(|store, ctx| answer = store.apply(&id(name), op, ctx).unwrap());
        Self { answer, ..next }
    }

    fn sets(self, name: &str, key: &str, value: impl Into<Json>) -> Self {
        self.does(name, set(key, value))
    }

    fn watches(self, name: &str, keys: &[&str]) -> Self {
        self.does(name, watch(keys))
    }

    /// Why the operation is refused, which must leave the store as it was.
    fn refuses(&self, name: &str, op: Operation) -> &'static str {
        let mut store = self.store.clone();
        let reason = store.apply(&id(name), op, &self.context()).unwrap_err();
        let [before, after] = [&self.store, &store].map(|s| serde_json::to_string(s).unwrap());
        assert_eq!(before, after);
        reason
    }

    /// A session at work, or one of the five with other work.
    fn with(mut self, name: &str, work: WorkingSet) -> Self {
        self.sessions.insert(id(name), work);
        self
    }

    fn without(mut self, name: &str) -> Self {
        self.sessions.remove(&id(name));
        self
    }

    /// The session has read all it was told.
    fn reads(mut self, name: &str) -> Self {
        self.read.insert(name.into(), self.step);
        self
    }

    /// What the session was told and hasn't read.
    fn notices(&self, name: &str) -> Vec<Notice> {
        let after = self.read.get(name).copied().unwrap_or(0);
        self.store.notices(&id(name), after)
    }

    /// And of which keys.
    fn told(&self, name: &str) -> Vec<String> {
        self.notices(name).into_iter().map(|n| n.key).collect()
    }

    fn notice(&self, name: &str, key: &str) -> Notice {
        let mut notices = self.notices(name).into_iter();
        notices.find(|n| n.key == key).expect("a notice of the key")
    }

    fn record(&self, key: &str) -> Record {
        self.store.status(key).remove(0)
    }

    fn value(&self, key: &str) -> Option<Json> {
        self.record(key).value
    }

    /// Which keys a read of this name finds.
    fn listed(&self, name: &str) -> Vec<String> {
        let answer = self.clone().does("a", state(name)).answer;
        answer.into_iter().map(|record| record.key).collect()
    }
}

/// `a` set the key once.
fn ready() -> Board {
    board().sets("a", KEY, "ready")
}

#[test]
fn reading_a_key_no_one_set_finds_nothing_and_takes_no_position() {
    let read = board().does("a", state(KEY));
    assert_eq!((read.answer.len(), read.store.position()), (0, 0));
}

#[test]
fn a_record_says_who_set_it_and_when() {
    let record = ready().record(KEY);
    let source = Source {
        kind: Writer::Session,
        id: "a".into(),
        at: 101,
    };
    assert_eq!(
        (record.version, record.position, record.source),
        (1, 1, source)
    );
}

#[test]
fn every_session_reads_the_same_record() {
    let read = ready().does("b", state(KEY));
    let all = read.clone().does("c", Operation::State { key: None });
    assert_eq!(read.answer, [read.record(KEY)]);
    assert_eq!(all.answer, read.answer);
}

#[test]
fn a_write_for_another_version_is_refused() {
    let write = |version| set(KEY, "lost").if_version(version);
    assert_eq!(board().refuses("a", write(1)), STALE);
    assert_eq!(ready().refuses("b", write(0)), STALE);
}

#[test]
fn a_write_for_the_current_version_or_for_any_makes_the_next() {
    let first = board().does("a", set(KEY, "started").if_version(0));
    let second = first.does("b", set(KEY, "passed").if_version(1));
    assert_eq!(second.record(KEY).version, 2);
    assert_eq!(second.sets("c", KEY, "started").record(KEY).version, 3);
}

/// `a` said it of another commit too, and only `d` watches.
fn another_commit() -> Board {
    let watched = board().watches("d", &[KEY]);
    let first = watched.does("a", set(KEY, "ready").at('a')).reads("d");
    first.does("a", set(KEY, "ready").at('b'))
}

#[test]
fn only_changing_the_commit_makes_a_new_version() {
    let record = another_commit().record(KEY);
    assert_eq!((record.version, record.commit), (2, Some(sha('b'))));
}

#[test]
fn only_changing_the_commit_wakes_those_who_watch() {
    let told = ["a", "b", "c", "d"].map(|name| another_commit().told(name).len());
    assert_eq!(told, [0, 0, 0, 1]);
}

#[test]
fn a_status_without_a_commit_is_stored_as_older_versions_did() {
    let saved = serde_json::to_value(ready().store).unwrap();
    let value = &saved["entries"][KEY]["value"]["Custom"];
    assert_eq!(value.get("commit"), None);
}

#[test]
fn a_key_holds_any_json() {
    let value = json!({"ranges": [[10, 40]], "known": true});
    let record = board().sets("a", KEY, value.clone()).record(KEY);
    assert_eq!(record.value, Some(value));
    assert_eq!(record.status, r#"{"ranges":[[10,40]],"known":true}"#);
}

#[test]
fn a_word_is_its_own_status() {
    let record = ready().record(KEY);
    assert_eq!(
        (record.value, record.status),
        (Some("ready".into()), "ready".into())
    );
}

#[test]
fn null_clears_a_key_and_keeps_its_version() {
    let cleared = ready().does("b", set(KEY, Json::Null).if_version(1));
    let record = cleared.record(KEY);
    assert_eq!((record.version, record.value), (2, None));
    assert_eq!(record.status, "cleared");
}

#[test]
fn a_key_that_holds_nothing_cannot_be_cleared() {
    for empty in [board(), ready().sets("a", KEY, Json::Null)] {
        let reason = empty.refuses("a", set(KEY, Json::Null));
        assert_eq!(reason, "no value to clear");
    }
}

#[test]
fn a_cleared_key_is_set_again_from_its_version() {
    let cleared = ready().sets("a", KEY, Json::Null);
    let again = |version| set(KEY, 4).if_version(version);
    assert_eq!(cleared.refuses("a", again(1)), STALE);
    assert_eq!(cleared.does("a", again(2)).record(KEY).version, 3);
}

#[test]
fn a_read_of_a_pattern_lists_the_keys_under_it() {
    let board = ready().next(Store::reflect_sessions);
    assert_eq!(board.listed("deploy/**"), [KEY]);
    assert_eq!(board.listed("substate/sessions/**").len(), 5);
    assert_eq!(board.listed("nothing/**"), NOBODY);
}

#[test]
fn a_read_of_everything_leaves_out_what_substate_sets() {
    let all = Operation::State { key: None };
    let board = ready().next(Store::reflect_sessions).does("a", all);
    assert_eq!(board.answer, [board.record(KEY)]);
}

const READY: &str = "release/ready";

/// `a` rules that every check and the deploy must pass, and `b` watches.
fn ruled() -> Board {
    let watched = board().watches("b", &[READY]);
    watched.does("a", rule(READY, &["checks/**", KEY]))
}

/// They have, for commit `a`.
fn all_passed() -> Board {
    let ruled = ruled().reads("b");
    let checks = ["checks/unit", "checks/e2e", KEY].into_iter();
    checks.fold(ruled, |board, key| {
        board.does("a", set(key, "passed").at('a'))
    })
}

#[test]
fn a_rule_starts_false_and_says_what_it_takes() {
    let made = ruled().record(READY);
    let detail = "True while checks/**, deploy/web are all passed for the same commit.";
    assert_eq!(
        (made.value, made.source.kind),
        (Some(false.into()), Writer::Service)
    );
    assert_eq!(made.detail.as_deref(), Some(detail));
}

#[test]
fn a_rule_is_true_once_every_input_holds_the_value_for_one_commit() {
    let record = all_passed().record(READY);
    assert_eq!((record.value, record.version), (Some(true.into()), 2));
    assert_eq!(record.commit, Some(sha('a')));
}

#[test]
fn a_rule_that_turns_tells_its_watchers_and_not_who_turned_it() {
    let board = all_passed();
    assert_eq!(
        (board.told("b"), board.told("a").len()),
        (vec![READY.into()], 0)
    );
}

#[test]
fn a_rule_turns_false_on_any_disagreement() {
    for other in [
        set("checks/unit", "passed").at('b'),
        set("checks/e2e", "failed").at('a'),
    ] {
        let record = all_passed().does("a", other).record(READY);
        assert_eq!((record.value, record.version), (Some(false.into()), 3));
    }
}

#[test]
fn a_rule_that_answers_the_same_is_not_published_again() {
    let failed = all_passed().does("a", set("checks/e2e", "failed").at('a'));
    let running = failed.does("a", set("checks/e2e", "running").at('a'));
    assert_eq!(running.record(READY).version, 3);
}

#[test]
fn a_ruled_key_is_not_set_by_hand() {
    let reason = ruled().refuses("a", set(READY, "passed"));
    assert_eq!(reason, "a rule sets this key");
}

#[test]
fn removing_a_rule_clears_its_key_for_anyone_to_set() {
    let removed = ruled().does("a", rule(READY, &[]));
    assert_eq!(removed.value(READY), None);
    assert_eq!(
        removed.sets("a", READY, "passed").value(READY),
        Some("passed".into())
    );
}

#[test]
fn a_rule_that_cannot_be_is_refused() {
    assert_eq!(
        board().refuses("a", rule(READY, &[])),
        "no rule for this key"
    );
    // One that would read itself, and names no key can have.
    for all in ["release/**", READY, "deploy/", "bad key"] {
        board().refuses("a", rule(READY, &[all]));
    }
}

const LINE: &str = "I push the shared type first";

#[test]
fn a_message_is_a_key_of_the_session_it_is_for() {
    let record = &board().does("a", tell("b", LINE)).answer[0];
    let key = "substate/sessions/b/messages";
    assert_eq!(
        (record.key.as_str(), record.status.as_str()),
        (key, "message")
    );
}

#[test]
fn a_message_wakes_only_the_session_it_is_for() {
    let told = board().does("a", tell("b", LINE));
    let line = Message {
        position: 1,
        from: "a".into(),
        branch: None,
        text: LINE.into(),
    };
    let heard = &told.notices("b")[0];
    assert_eq!((heard.kind, &heard.messages), (Kind::Changed, &vec![line]));
    assert_eq!((heard.told.len(), told.told("a").len()), (0, 0));
}

#[test]
fn a_message_is_heard_once_whatever_comes_after_it() {
    let read = board().does("a", tell("b", LINE)).reads("b");
    let next = read.clone().does("c", tell("b", "Done with src/ab"));
    let messages = next.notices("b").remove(0).messages;
    assert_eq!(read.told("b"), NOBODY);
    assert_eq!((messages.len(), messages[0].from.as_str()), (1, "c"));
}

#[test]
fn a_message_that_cannot_be_delivered_is_refused() {
    for (to, text, reason) in [
        ("zz", "hello", "no active session has that name"),
        ("a", "hello", "a session cannot tell itself"),
        (
            "b",
            "two\nlines",
            "a message is one line of up to 400 characters",
        ),
    ] {
        assert_eq!(board().refuses("a", tell(to, text)), reason);
    }
}

#[test]
fn a_key_cleared_long_ago_is_forgotten_unless_people_set_it() {
    let entry = |value: Json, at: u64| {
        json!({
            "value": {"Custom": {"value": value, "detail": null, "link": null}},
            "version": 2, "position": 1, "changed": ["a"],
            "source": {"kind": "service", "id": BUILT_IN_SOURCE, "at": at},
        })
    };
    let saved = json!({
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
    });
    let mut store: Store = serde_json::from_value(saved).unwrap();
    store.forget(10);
    let left: Vec<_> = store.statuses().map(|record| record.key).collect();
    let kept = [
        "ci/new",
        "ci/passed",
        KEY,
        "substate/heads/main",
        "substate/roles/fixer",
    ];
    assert_eq!(left, kept);
}
