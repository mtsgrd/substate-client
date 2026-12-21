use super::*;
use substate_protocol::{Advice, MachineId, PersonId, RepositoryId, keys::Operation};

const KEY: &str = "deploy/web";

fn actor(session: &str) -> Registration {
    let person = PersonId("dev".into());
    Registration {
        scope: Scope {
            repository: RepositoryId("repo".into()),
            audience: Audience::Personal(person.clone()),
        },
        person,
        machine: MachineId("laptop".into()),
        session: SessionId(session.into()),
    }
}

fn work(id: &str) -> WorkingSet {
    let mut fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../../tests/fixtures/login.json")).unwrap();
    let mut work: WorkingSet = serde_json::from_value(fixture["steps"][0]["work"].take()).unwrap();
    work.report = ReportId(id.into());
    work
}

fn separate_lines() -> WorkingSet {
    let mut separate = work("other lines");
    let lines = separate
        .files
        .values_mut()
        .next()
        .unwrap()
        .as_mut()
        .unwrap();
    lines[0].start = lines[0].end.checked_add(1).unwrap();
    lines[0].end = lines[0].start;
    separate
}

fn set(status: &str) -> Operation {
    Operation::Set {
        key: KEY.into(),
        value: status.into(),
        commit: None,
        detail: None,
        link: None,
        paths: vec![],
        if_version: None,
    }
}

#[test]
fn retries_are_immutable_and_session_local() {
    let mut service = Memory::default();
    let a = actor("login");
    let mut changed = work("one");
    changed.files.clear();
    assert_eq!(service.report(&a, work("one")), Ok(1));
    assert!(service.report(&a, changed).is_err());
    assert_eq!(service.report(&actor("expiry"), work("one")), Ok(2));
    assert_eq!(service.report(&a, work("one")), Ok(1));
    let batch = service.wait(&a, 0).unwrap().unwrap();
    assert_eq!(batch.position, 2);
    assert_eq!(batch.signals().count(), 1);
}

#[test]
fn pending_notes_follow_the_wake_in_the_same_batch() {
    let mut service = Memory::default();
    let a = actor("login");
    let b = actor("expiry");
    service.report(&a, work("first")).unwrap();
    service.report(&b, separate_lines()).unwrap();
    assert_eq!(service.wait(&a, 0), Ok(None));
    service.report(&b, work("overlap")).unwrap();
    let batch = service.wait(&a, 0).unwrap().unwrap();
    // The note waited in the notes key and rides along with the advice.
    assert_eq!(
        batch
            .signals()
            .map(|s| (s.position, s.advice))
            .collect::<Vec<_>>(),
        [(2, Advice::Note), (3, Advice::Continue)]
    );
    assert_eq!(service.wait(&a, batch.position), Ok(None));
}

#[test]
fn another_persons_scope_is_refused() {
    let mut service = Memory::default();
    let mut other = actor("login");
    other.person = PersonId("other".into());
    assert!(service.report(&other, work("one")).is_err());
    assert!(service.wait(&other, 0).is_err());
    assert!(service.keys(&other, set("ready")).is_err());
}

#[test]
fn a_status_wakes_its_subscriber_and_a_read_takes_no_position() {
    let mut service = Memory::with_clock(|| 100);
    let a = actor("login");
    let b = actor("expiry");
    assert_eq!(service.keys(&a, set("ready")), Err("inactive session"));
    service.report(&a, work("first")).unwrap();
    service.report(&b, separate_lines()).unwrap();
    let keys = vec![KEY.to_string()];
    service.keys(&b, Operation::Subscribe { keys }).unwrap();

    let records = service.keys(&a, set("ready")).unwrap();
    assert_eq!(records[0].status, "ready");
    assert_eq!(records[0].source.at, 100);
    let batch = service.wait(&b, 0).unwrap().unwrap();
    assert_eq!(batch.position, records[0].position);
    // The note about separate lines rides along with the change.
    assert_eq!(
        batch
            .keys
            .iter()
            .map(|n| (n.key.as_str(), n.kind))
            .collect::<Vec<_>>(),
        [
            ("substate/sessions/expiry/notes", keys::Kind::Noted),
            (KEY, keys::Kind::Changed)
        ]
    );

    let key = Some(KEY.to_string());
    let read = service.keys(&b, Operation::State { key }).unwrap();
    assert_eq!(read, records);
    assert_eq!(service.wait(&b, batch.position), Ok(None));
}

#[test]
fn ending_clears_work_and_forgets_the_sessions_reports() {
    let mut service = Memory::default();
    let a = actor("login");
    let b = actor("expiry");
    service.report(&a, work("first")).unwrap();
    service.report(&b, work("overlap")).unwrap();
    let before = service.wait(&b, 0).unwrap().unwrap();
    assert_eq!(before.signals().next().unwrap().advice, Advice::Yield);

    service.keys(&a, Operation::End).unwrap();
    let after = service.wait(&b, before.position).unwrap().unwrap();
    assert_eq!(after.position, 3);
    assert_eq!(after.signals().next().unwrap().advice, Advice::Resume);
    assert_eq!(after.signals().next().unwrap().report, expiry_report(3));
    assert_eq!(service.wait(&a, 0), Ok(None));

    // A repeated End changes nothing. The returning session starts afresh,
    // so an ID it used before the End names new work.
    service.keys(&a, Operation::End).unwrap();
    assert_eq!(service.wait(&b, after.position), Ok(None));
    assert_eq!(service.report(&a, work("first")), Ok(4));
    assert_eq!(service.keys(&a, set("ready")).unwrap()[0].position, 5);
}

#[test]
fn advice_is_a_key_of_the_sessions_own_that_only_it_is_told() {
    let mut service = Memory::default();
    let a = actor("login");
    let b = actor("expiry");
    service.report(&a, work("first")).unwrap();
    service.report(&b, work("overlap")).unwrap();
    let advice = "substate/sessions/expiry/advice";
    let read = |service: &mut Memory, who: &Registration| {
        let key = Some(advice.to_string());
        service.keys(who, Operation::State { key }).unwrap()
    };
    assert_eq!(read(&mut service, &a)[0].status, "yield");

    // Another session may watch it: it hears that the key changed, never
    // what was said.
    let keys = vec!["substate/sessions/*/advice".to_string()];
    service.keys(&a, Operation::Subscribe { keys }).unwrap();
    service.report(&b, work("again")).unwrap();
    let mine = service.wait(&b, 0).unwrap().unwrap();
    assert_eq!(mine.keys[0].key, advice);
    assert!(!mine.keys[0].told.is_empty());
    let theirs = service.wait(&a, 2).unwrap().unwrap();
    let seen: Vec<_> = theirs.keys.iter().filter(|n| n.key == advice).collect();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].told.is_empty() && theirs.signals().next().is_none());

    // Ending clears it with the rest of the session's keys.
    service.keys(&b, Operation::End).unwrap();
    assert_eq!(read(&mut service, &a)[0].status, "cleared");
}
