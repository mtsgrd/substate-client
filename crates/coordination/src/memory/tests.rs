//! The engine behind one person's sessions, as their clients use it.
use super::*;
use substate_protocol::keys::{Operation, Record};
use substate_protocol::{Advice, MachineId, PersonId, RepositoryId};
use substate_testkit::keys::{landed, set, state, watch};
use substate_testkit::{FILE, Work, editing, id, lines, pushed, sha, work};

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
        session: id(session),
    }
}

/// The service and the sessions that use it. Each step gives it after that.
struct Local {
    service: Memory,
    /// The last position a step took.
    position: u64,
    /// The next report's ID.
    reports: u32,
}

fn local() -> Local {
    Local {
        service: Memory::with_clock(|| 100),
        position: 0,
        reports: 0,
    }
}

impl Local {
    fn reports(mut self, name: &str, work: WorkingSet) -> Self {
        self.reports += 1;
        let report = ReportId(self.reports.to_string());
        let work = WorkingSet { report, ..work };
        self.position = self.service.report(&actor(name), work).unwrap();
        self
    }

    fn does(mut self, name: &str, op: Operation) -> Self {
        self.service.keys(&actor(name), op).unwrap();
        self
    }

    fn reads(&mut self, name: &str, key: &str) -> Record {
        self.service
            .keys(&actor(name), state(key))
            .unwrap()
            .remove(0)
    }

    /// What wakes a session that has heard all up to this position.
    fn wakes(&self, name: &str, after: u64) -> Option<Batch> {
        self.service.wait(&actor(name), after).unwrap()
    }
}

/// `login` is ahead of `expiry` on the same lines.
fn overlapping() -> Local {
    local()
        .reports("login", pushed(1..=5))
        .reports("expiry", pushed(1..=5))
}

fn advice(batch: &Batch) -> Vec<(u64, Advice)> {
    batch.signals().map(|s| (s.position, s.advice)).collect()
}

#[test]
fn a_report_sent_again_answers_with_its_first_position() {
    let mut service = Memory::default();
    let mut report = |name| service.report(&actor(name), work());
    let answers = [report("login"), report("expiry"), report("login")];
    assert_eq!(answers, [Ok(1), Ok(2), Ok(1)]);
}

#[test]
fn a_report_id_is_never_taken_for_other_work() {
    let mut service = Memory::default();
    service.report(&actor("login"), work()).unwrap();
    let changed = service.report(&actor("login"), editing(1..=5));
    assert_eq!(changed, Err(REUSED_REPORT));
}

#[test]
fn an_overlap_wakes_both_at_its_position() {
    let batch = overlapping().wakes("login", 0).unwrap();
    assert_eq!(
        (batch.position, advice(&batch)),
        (2, vec![(2, Advice::Continue)])
    );
}

/// `expiry` is on other lines of the file, which `login` is not woken for.
fn noted() -> Local {
    local()
        .reports("login", pushed(1..=5))
        .reports("expiry", pushed(6..=6))
}

#[test]
fn a_note_wakes_no_one() {
    assert_eq!(noted().wakes("login", 0), None);
}

#[test]
fn pending_notes_follow_the_wake_in_the_same_batch() {
    let met = noted().reports("expiry", pushed(1..=5));
    let batch = met.wakes("login", 0).unwrap();
    assert_eq!(advice(&batch), [(2, Advice::Note), (3, Advice::Continue)]);
    assert_eq!(met.wakes("login", batch.position), None);
}

#[test]
fn another_persons_scope_is_refused() {
    let mut service = Memory::default();
    let mut other = actor("login");
    other.person = PersonId("other".into());
    assert!(service.report(&other, work()).is_err());
    assert!(service.wait(&other, 0).is_err());
    assert!(service.keys(&other, set(KEY, "ready")).is_err());
}

#[test]
fn a_session_that_has_not_reported_sets_nothing() {
    let refused = local().service.keys(&actor("login"), set(KEY, "ready"));
    assert_eq!(refused, Err("inactive session"));
}

/// `expiry` watches the key that `login` set, and has a note waiting.
fn told_of_a_key() -> Local {
    noted()
        .does("expiry", watch(&[KEY]))
        .does("login", set(KEY, "ready"))
}

#[test]
fn a_change_wakes_its_watcher_and_brings_the_notes_along() {
    let batch = told_of_a_key().wakes("expiry", 0).unwrap();
    let told: Vec<_> = batch
        .keys
        .iter()
        .map(|n| (n.key.as_str(), n.kind))
        .collect();
    let notes = ("substate/sessions/expiry/notes", keys::Kind::Noted);
    assert_eq!(told, [notes, (KEY, keys::Kind::Changed)]);
}

#[test]
fn a_read_takes_no_position() {
    let mut told = told_of_a_key();
    let record = told.reads("expiry", KEY);
    assert_eq!((record.status.as_str(), record.source.at), ("ready", 100));
    assert_eq!(told.wakes("expiry", 0).unwrap().position, record.position);
    assert_eq!(told.wakes("expiry", record.position), None);
}

#[test]
fn ending_frees_those_who_waited() {
    let ended = overlapping().does("login", Operation::End);
    let batch = ended.wakes("expiry", 2).unwrap();
    let freed = batch.signals().next().unwrap();
    assert_eq!(
        (freed.advice, &freed.report),
        (Advice::Resume, &expiry_report(3))
    );
    assert_eq!((batch.position, ended.wakes("login", 0)), (3, None));
}

#[test]
fn ending_again_changes_nothing() {
    let twice = overlapping()
        .does("login", Operation::End)
        .does("login", Operation::End);
    assert_eq!(twice.wakes("expiry", 3), None);
}

#[test]
fn a_session_that_returns_starts_afresh() {
    let mut service = Memory::default();
    let login = actor("login");
    service.report(&login, work()).unwrap();
    service.keys(&login, Operation::End).unwrap();
    // The same ID as before the end names new work.
    assert_eq!(service.report(&login, work()), Ok(3));
    assert_eq!(
        service.keys(&login, set(KEY, "ready")).unwrap()[0].position,
        4
    );
}

const ADVICE: &str = "substate/sessions/expiry/advice";

#[test]
fn advice_is_a_key_that_ending_clears() {
    let mut ended = overlapping().does("expiry", Operation::End);
    assert_eq!(overlapping().reads("login", ADVICE).status, "yield");
    assert_eq!(ended.reads("login", ADVICE).status, "cleared");
}

#[test]
fn only_the_session_advised_is_told_what_was_said() {
    let watched = overlapping().does("login", watch(&["substate/sessions/*/advice"]));
    let told = |name, after| {
        let mut keys = watched.wakes(name, after).unwrap().keys;
        keys.retain(|notice| notice.key == ADVICE);
        keys.remove(0).told.len()
    };
    // `login` hears that the key changed, never what it says.
    assert_eq!((told("expiry", 0), told("login", 2)), (1, 0));
}

/// CI says `login` landed, which `expiry` shares lines with.
fn landed_login() -> Local {
    let on = |branch: &str, work: WorkingSet| WorkingSet {
        default_branch: Some("main".into()),
        ..work.branch(branch)
    };
    let three = local()
        .reports("login", on("login", editing(1..=5)))
        .reports("expiry", on("expiry", editing(3..=8)))
        .reports(
            "billing",
            on("billing", work().and("src/billing.rs", 1..=5)),
        );
    three.does("login", landed("login", 'c'))
}

#[test]
fn a_landing_your_ci_reports_tells_whoever_shares_its_lines() {
    let batch = landed_login().wakes("expiry", 3).unwrap();
    let notices: Vec<_> = batch.notices().collect();
    let notice = notices[0];
    assert_eq!((notices.len(), notice.branch.as_str()), (1, "main"));
    assert_eq!(
        (&notice.head, notice.path.as_deref()),
        (&sha('c'), Some(FILE))
    );
    assert_eq!(notice.lines, Some(lines(3..=5)));
}

#[test]
fn a_landing_moves_the_head_and_wakes_no_one_else() {
    let mut landed = landed_login();
    assert_eq!(landed.wakes("billing", 3), None);
    assert_eq!(
        landed.reads("billing", "substate/heads/main").commit,
        Some(sha('c'))
    );
}

/// `login` set the key at 100 for this many seconds, and it is 105 when the
/// service next looks.
fn after_five_seconds(lasting: u64) -> Local {
    use substate_testkit::keys::With;
    let both = local().reports("login", work()).reports("expiry", work());
    let watched = both.does("expiry", watch(&[KEY]));
    let mut set = watched.does("login", set(KEY, "ready").lasting(lasting));
    set.service.clock = || 105;
    set.service.expire();
    set
}

#[test]
fn a_key_whose_time_is_up_clears() {
    let mut expired = after_five_seconds(5);
    let value = expired.reads("login", KEY).value;
    assert_eq!((value, expired.service.next_expiry()), (None, None));
}

#[test]
fn a_key_with_time_left_stays() {
    let mut lasts = after_five_seconds(8);
    let value = lasts.reads("login", KEY).value;
    assert_eq!(
        (value, lasts.service.next_expiry()),
        (Some("ready".into()), Some(3))
    );
}
