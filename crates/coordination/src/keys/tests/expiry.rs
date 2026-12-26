//! Keys that clear by themselves.
use super::*;

const LANDED: &str = "land/login";

/// `a` set the key for five seconds, at 101, while `b` watches it.
fn lasting() -> Board {
    let watched = board().watches("b", &["**"]);
    watched.does("a", set(KEY, "ready").lasting(5))
}

impl Board {
    /// The time is this now.
    fn at(mut self, now: u64) -> Self {
        self.step = now - 101;
        self
    }

    fn expires(self) -> Self {
        self.next(|store, ctx| {
            store.expire(ctx);
        })
    }

    /// CI's word of the landing, which lasts this long if it says.
    fn ci_says(self, value: &str, expires_at: Option<u64>) -> Self {
        let report = Reported {
            value: value.into(),
            expires_at,
            ..Reported::default()
        };
        self.next(|store, ctx| {
            let current = [(LANDED.to_owned(), report)].into();
            store.reflect_source("ci", &["land/**".into()], current, ctx);
            store.date_landings();
        })
    }
}

#[test]
fn a_key_says_when_it_expires() {
    assert_eq!(lasting().record(KEY).expires_at, Some(107));
}

#[test]
fn a_key_stays_until_its_time() {
    let early = lasting().at(106).expires();
    assert_eq!(early.value(KEY), Some("ready".into()));
}

#[test]
fn a_key_whose_time_is_up_clears_and_wakes_who_watches_it() {
    let expired = lasting().reads("b").at(107).expires();
    let record = expired.record(KEY);
    assert_eq!((record.value, record.version), (None, 2));
    assert_eq!(record.expires_at, None);
    assert_eq!(record.source.id, EXPIRY_SOURCE);
    assert_eq!(expired.told("b"), [KEY]);
}

#[test]
fn setting_a_key_again_starts_its_time_again_or_ends_it() {
    let longer = lasting().does("a", set(KEY, "ready").lasting(50));
    let lasts = lasting().sets("a", KEY, "ready");
    assert_eq!(longer.record(KEY).expires_at, Some(153));
    assert_eq!(lasts.record(KEY).expires_at, None);
}

#[test]
fn an_expired_key_is_forgotten_in_time() {
    let mut store = lasting().at(107).expires().store;
    store.forget(107);
    assert_eq!(store.status(KEY), []);
}

/// CI said at 102 that the branch landed, and `b` watches and has read it.
fn landed() -> Board {
    let watched = board().watches("b", &["land/*"]);
    watched.ci_says("landed", None).reads("b")
}

#[test]
fn a_finished_landing_has_thirty_days() {
    assert_eq!(landed().record(LANDED).expires_at, Some(102 + LANDED_FOR));
}

#[test]
fn a_finished_landing_goes_and_wakes_no_one() {
    let gone = landed().at(102 + LANDED_FOR).expires();
    let left = (gone.store.status(LANDED), gone.told("b"));
    assert_eq!(left, (vec![], vec![]));
}

#[test]
fn a_landing_under_way_has_no_end() {
    let running = board().ci_says("running", None);
    assert_eq!(running.record(LANDED).expires_at, None);
}

#[test]
fn the_same_report_for_longer_is_no_news() {
    let first = board()
        .watches("b", &["land/*"])
        .ci_says("landed", Some(200));
    let again = first.reads("b").ci_says("landed", Some(300));
    let record = again.record(LANDED);
    assert_eq!((record.expires_at, record.version), (Some(300), 1));
    assert_eq!(again.told("b"), NOBODY);
}

#[test]
fn a_report_without_a_time_keeps_the_landings_own() {
    let again = board().ci_says("landed", None).ci_says("landed", None);
    assert_eq!(again.record(LANDED).expires_at, Some(101 + LANDED_FOR));
}
