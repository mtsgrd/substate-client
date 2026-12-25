mod reconnect;

use super::*;
use crate::testing::{lines, working_set};
use Advice::*;

fn id(name: &str) -> SessionId {
    SessionId(name.into())
}

type Event = (SessionId, Advice, Option<Lines>);

fn on(name: &str, advice: Advice, start: u32, end: u32) -> Event {
    (id(name), advice, Some(lines(start, end)))
}

fn pair(advice: Advice) -> [Event; 2] {
    [(id("a"), advice, None), (id("b"), advice, None)]
}

/// A goes first on the whole file, and B waits for it.
fn file_order() -> [Event; 2] {
    [(id("a"), Continue, None), (id("b"), Yield, None)]
}

/// B's advice on each report: what, where, and whether it waits already.
fn for_b(events: &[(SessionId, Signal)]) -> Vec<(Advice, &str, bool)> {
    let b = id("b");
    events
        .iter()
        .filter(|(to, signal)| *to == b && !signal.repeat)
        .map(|(_, signal)| (signal.advice, signal.path.as_str(), signal.waiting))
        .collect()
}

#[test]
fn a_session_already_waiting_hears_more_waiting_with_its_next_wake() {
    let mut coordinator = Coordinator::default();
    let mut position = 0;
    let mut report = |coordinator: &mut Coordinator, name: &str, paths: &[&str]| {
        position += 1;
        let files = paths
            .iter()
            .map(|path| ((*path).to_owned(), Some(vec![lines(1, 5)])))
            .collect();
        // The others are pushed: b, still editing, waits for them.
        let work = WorkingSet {
            pushed: name != "b",
            ..working_set(&position.to_string(), "main", files)
        };
        coordinator.apply(&id(name), position, work)
    };
    report(&mut coordinator, "a", &["p.rs"]);
    report(&mut coordinator, "c", &["q.rs"]);
    // Told to wait for the first time, b wakes.
    let first = report(&mut coordinator, "b", &["p.rs"]);
    assert_eq!(for_b(&first), [(Yield, "p.rs", false)]);
    // Waiting for a already, it is not woken to wait for c as well.
    let more = report(&mut coordinator, "b", &["p.rs", "q.rs"]);
    assert_eq!(for_b(&more), [(Yield, "q.rs", true)]);
    // Freed of a while c still holds it, b hears of it with the next wake.
    let freed = coordinator.expire(&id("a"), 10, ReportId("10".into()));
    assert_eq!(for_b(&freed), [(Resume, "p.rs", true)]);
    // That wake comes once nothing holds it.
    let last = coordinator.expire(&id("c"), 11, ReportId("11".into()));
    assert_eq!(for_b(&last), [(Resume, "q.rs", false)]);
}

/// B's yields to pushed branches: whose, and which branch to build on.
fn builds(events: &[(SessionId, Signal)]) -> Vec<(String, Option<BuildOn>)> {
    events
        .iter()
        .filter(|(to, signal)| *to == id("b") && signal.advice == Yield && signal.pushed)
        .map(|(_, signal)| (signal.branch.clone().unwrap(), signal.build_on.clone()))
        .collect()
}

/// B edits where C's branch and D's, both pushed, are ahead of it.
fn behind_two_pushed(d_holds_c: bool) -> Vec<(String, Option<BuildOn>)> {
    let mut coordinator = Coordinator::default();
    let mut position = 0;
    let mut report = |name: &str, paths: &[&str], commits: Vec<String>| {
        position += 1;
        let files = paths
            .iter()
            .map(|path| ((*path).to_owned(), Some(vec![lines(1, 5)])))
            .collect();
        let work = WorkingSet {
            pushed: name != "b",
            branch: Some(format!("{name}/work")),
            commits,
            ..working_set(&position.to_string(), "main", files)
        };
        coordinator.apply(&id(name), position, work)
    };
    let c = "c".repeat(40);
    report("c", &["p.rs"], vec![c.clone()]);
    let mut d = vec!["d".repeat(40)];
    if d_holds_c {
        d.push(c);
    }
    report("d", &["q.rs"], d);
    builds(&report("b", &["p.rs", "q.rs"], Vec::new()))
}

#[test]
fn of_several_pushed_branches_ahead_advice_names_the_one_holding_the_rest() {
    // D is built on C: build on D, which holds it.
    let held = behind_two_pushed(true);
    let on_d = BuildOn::Other("d/work".into());
    assert_eq!(
        held,
        [
            ("c/work".into(), Some(on_d)),
            ("d/work".into(), Some(BuildOn::This))
        ]
    );
    // Neither holds the other: build on neither yet.
    let apart = behind_two_pushed(false);
    let neither = Some(BuildOn::Neither);
    assert_eq!(
        apart,
        [
            ("c/work".into(), neither.clone()),
            ("d/work".into(), neither)
        ]
    );
}

/// Send complete snapshots in service order. Check the source of every
/// delivery here so the cases can focus on the recipients and affected lines.
struct Scenario {
    coordinator: Coordinator,
    position: u64,
    path: &'static str,
    base: &'static str,
    /// The commit that last changed the path, when the client names one.
    file_base: Option<&'static str>,
    /// The commit that last changed it on the branch's head, and each
    /// reported range there, when the client maps them.
    rebased: Option<(&'static str, Vec<(u32, u32)>)>,
    /// Reports come from branches still being edited, not yet pushed.
    editing: bool,
    /// The last report's deliveries, whole.
    last: Vec<(SessionId, Signal)>,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            coordinator: Coordinator::default(),
            position: 0,
            path: "src/lib.rs",
            base: "main",
            file_base: None,
            rebased: None,
            editing: false,
            last: Vec::new(),
        }
    }
}

impl Scenario {
    /// Every report meets a coordinator just loaded, as after a restart.
    fn reload(&mut self) {
        let loaded = Coordinator::restore(&self.coordinator.saved().unwrap()).unwrap();
        let live = std::mem::replace(&mut self.coordinator, loaded);
        self.coordinator.generated = live.generated;
        self.coordinator.tally = live.tally;
    }

    fn edit(&mut self, name: &str, ranges: &[(u32, u32)]) -> Vec<Event> {
        self.snapshot(
            name,
            Some(ranges.iter().map(|&(s, e)| lines(s, e)).collect()),
        )
    }

    fn snapshot(&mut self, name: &str, ranges: Option<Vec<Lines>>) -> Vec<Event> {
        self.report(name, ranges, None)
    }

    fn committed(&mut self, name: &str, origin: &str, span: Option<Lines>) -> Vec<Event> {
        self.report(name, span.map(|lines| vec![lines]), Some(origin))
    }

    fn report(
        &mut self,
        name: &str,
        ranges: Option<Vec<Lines>>,
        origin: Option<&str>,
    ) -> Vec<Event> {
        self.position += 1;
        let mut files = BTreeMap::new();
        if !ranges.as_ref().is_some_and(Vec::is_empty) {
            files.insert(self.path.into(), ranges);
        }
        let work = WorkingSet {
            bases: self
                .file_base
                .filter(|_| files.values().any(Option::is_some))
                .map(|commit| (self.path.into(), commit.repeat(40)))
                .into_iter()
                .collect(),
            rebased: self
                .rebased
                .clone()
                .filter(|_| files.values().any(Option::is_some))
                .map(|(commit, ranges)| {
                    let lines = ranges.iter().map(|&(s, e)| lines(s, e)).collect();
                    let base = commit.repeat(40);
                    (self.path.into(), substate_protocol::Rebased { base, lines })
                })
                .into_iter()
                .collect(),
            pushed: !self.editing,
            origins: origin
                .into_iter()
                .map(|sha| (self.path.into(), sha.into()))
                .collect(),
            ..working_set(&self.position.to_string(), self.base, files)
        };
        work.validate().unwrap();
        let events = self.coordinator.apply(&id(name), self.position, work);
        self.reload();
        self.last.clone_from(&events);
        self.check(events)
    }

    fn current(&self, name: &str) -> Vec<Event> {
        self.coordinator
            .current(&id(name))
            .into_iter()
            .map(|signal| {
                assert_eq!(signal.path, self.path);
                (id(name), signal.advice, signal.lines)
            })
            .collect()
    }

    fn expire(&mut self, name: &str) -> Vec<Event> {
        self.position += 1;
        let events = self.coordinator.expire(
            &id(name),
            self.position,
            ReportId(self.position.to_string()),
        );
        self.check(events)
    }

    fn check(&self, events: Vec<(SessionId, Signal)>) -> Vec<Event> {
        events
            .into_iter()
            .map(|(to, signal)| {
                assert_eq!(signal.position, self.position);
                assert_eq!(signal.report.0, self.position.to_string());
                assert_eq!(signal.path, self.path);
                (to, signal.advice, signal.lines)
            })
            .collect()
    }
}

#[test]
fn adding_lines_does_not_inherit_the_age_of_the_path() {
    let mut s = Scenario::default();
    assert!(s.edit("a", &[(1, 5)]).is_empty());
    assert_eq!(s.edit("b", &[(6, 10)]), pair(Note));
    assert_eq!(
        s.edit("a", &[(1, 10)]),
        [on("a", Yield, 6, 10), on("b", Continue, 6, 10)]
    );
    assert_eq!(
        s.edit("b", &[(1, 10)]),
        [on("a", Continue, 1, 5), on("b", Yield, 1, 5)]
    );
    // Dropping lines while a still changes the file keeps b in line.
    assert!(s.edit("a", &[(1, 3), (9, 10)]).is_empty());
    // Lines a adds back are newer: b goes first on them, still behind a
    // on 1–3.
    assert_eq!(
        s.edit("a", &[(1, 10)]),
        [on("a", Yield, 4, 8), on("b", Continue, 4, 8)]
    );
    assert_eq!(s.edit("b", &[]), [on("a", Resume, 4, 10)]);
}

#[test]
fn all_intersections_are_normalised_including_the_last_line() {
    let mut s = Scenario::default();
    let max = u32::MAX;
    s.edit("a", &[(max, max), (1, 2), (7, 9), (6, 8), (1, 2)]);
    assert_eq!(
        s.edit("b", &[(2, max)]),
        [
            on("a", Continue, 2, 2),
            on("a", Continue, 6, 9),
            on("a", Continue, max, max),
            on("b", Yield, 2, 2),
            on("b", Yield, 6, 9),
            on("b", Yield, max, max),
        ]
    );
    assert!(s.edit("a", &[(1, 2), (6, 9), (max, max)]).is_empty());
    assert!(s.edit("b", &[(10, max), (2, 9)]).is_empty());
}

#[test]
fn only_the_first_remaining_reporter_can_continue() {
    let mut s = Scenario::default();
    // Lexical session order is deliberately different from service order.
    s.edit("z", &[(1, 10)]);
    s.edit("b", &[(1, 7)]);
    assert_eq!(
        s.edit("a", &[(1, 10)]),
        [on("a", Yield, 1, 10), on("z", Continue, 8, 10)]
    );
    assert_eq!(
        s.edit("z", &[]),
        [
            on("a", Yield, 1, 7),
            on("a", Resume, 8, 10),
            on("b", Resume, 1, 7),
        ]
    );
    assert_eq!(s.edit("b", &[]), [on("a", Resume, 1, 7)]);
}

#[test]
fn expiry_is_idempotent_and_rejoining_starts_at_the_back() {
    let mut s = Scenario::default();
    for name in ["a", "b", "c", "d"] {
        s.edit(name, &[(1, 10)]);
    }
    assert!(s.expire("b").is_empty());
    assert_eq!(
        s.expire("a"),
        [on("c", Resume, 1, 10), on("d", Yield, 1, 10)]
    );
    assert!(s.expire("a").is_empty());
    assert_eq!(s.edit("a", &[(1, 10)]), [on("a", Yield, 1, 10)]);
    assert_eq!(s.current("c"), [on("c", Continue, 1, 10)]);
    assert_eq!(
        s.expire("c"),
        [on("a", Yield, 1, 10), on("d", Resume, 1, 10)]
    );
    assert_eq!(s.expire("d"), [on("a", Resume, 1, 10)]);
}

#[test]
fn a_shared_file_base_compares_ranges_across_different_bases() {
    let mut s = Scenario {
        file_base: Some("a"),
        ..Scenario::default()
    };
    s.edit("a", &[(1, 10)]);
    // Rebased onto a later commit that left this file alone.
    s.base = "later";
    assert_eq!(s.edit("b", &[(40, 50)]), pair(Note));
    assert_eq!(
        s.edit("b", &[(5, 8)]),
        [on("a", Continue, 5, 8), on("b", Yield, 5, 8)]
    );

    // The later base changed the file, so its lines no longer line up:
    // a, pushed first, goes first on all of it.
    s.file_base = Some("b");
    assert_eq!(s.edit("b", &[(5, 8)]), file_order());
}

#[test]
fn ranges_rebased_onto_a_later_base_compare_and_keep_their_age() {
    let mut s = Scenario {
        file_base: Some("a"),
        // The branch has since added two lines above them.
        rebased: Some(("b", vec![(12, 14)])),
        ..Scenario::default()
    };
    s.edit("a", &[(10, 12)]);
    s.base = "later";
    s.file_base = Some("b");
    s.rebased = None;
    assert_eq!(s.edit("b", &[(30, 31)]), pair(Note));
    assert_eq!(
        s.edit("b", &[(13, 13)]),
        [on("a", Continue, 13, 13), on("b", Yield, 13, 13)]
    );

    // Once b's branch moves on, lines no longer line up until a maps them.
    s.file_base = Some("c");
    assert_eq!(s.edit("b", &[(23, 23)]), file_order());
    s.base = "main";
    s.file_base = Some("a");
    s.rebased = Some(("c", vec![(22, 24)]));
    // a still came first: its rebased ranges keep their age.
    assert_eq!(
        s.edit("a", &[(10, 12)]),
        [on("a", Continue, 23, 23), on("b", Yield, 23, 23)]
    );
}

#[test]
fn a_session_told_to_wait_keeps_its_place_among_those_yet_to_push() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 10)]);
    // b pushes after a, so it waits, and its place is the moment it began.
    assert_eq!(
        s.edit("b", &[(5, 8)]),
        [on("a", Continue, 5, 8), on("b", Yield, 5, 8)]
    );
    // c, still editing, waits too, behind b.
    s.editing = true;
    assert_eq!(s.edit("c", &[(6, 7)]), [on("c", Yield, 6, 7)]);
    // a lands and leaves the file: b goes on, and c waits for b.
    assert_eq!(
        s.snapshot("a", Some(vec![])),
        [on("b", Resume, 5, 8), on("c", Yield, 6, 7)]
    );
    // b rebases onto main with a in it, editing again: until c rebases
    // too, their lines can't be compared, so b, which began waiting
    // first, goes first on the whole file.
    s.base = "main with a";
    assert_eq!(
        s.edit("b", &[(5, 8)]),
        [(id("b"), Continue, None), (id("c"), Yield, None)]
    );
    // Once they compare again, neither has pushed, so b keeps its place.
    assert_eq!(
        s.edit("c", &[(6, 7)]),
        [on("b", Continue, 6, 7), on("c", Yield, 6, 7)]
    );
}

#[test]
fn a_waiter_is_woken_to_build_on_the_branch_ahead_once_it_is_pushed() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 10)]);
    s.editing = true;
    s.edit("b", &[(5, 8)]);
    s.edit("c", &[(6, 7)]);
    // a lands: c waits for b, which hasn't pushed.
    s.snapshot("a", Some(vec![]));
    let told = |s: &Scenario, to: &str| {
        s.last
            .iter()
            .find(|(id, _)| id.0 == to)
            .map(|(_, signal)| signal.clone())
    };
    assert!(!told(&s, "c").unwrap().pushed);
    // b pushes: c is woken to build on it, though it waits for b already.
    s.editing = false;
    assert_eq!(s.edit("b", &[(5, 8)]), [on("c", Yield, 6, 7)]);
    let signal = told(&s, "c").unwrap();
    assert!(signal.pushed && !signal.repeat, "{signal:?}");
}

#[test]
fn finished_work_pushed_from_behind_an_unpushed_branch_goes_first() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 10)]);
    s.editing = true;
    s.edit("b", &[(5, 8)]);
    s.edit("c", &[(6, 7)]);
    // a lands: b goes on, still unpushed, and c waits for it.
    s.snapshot("a", Some(vec![]));
    // c pushes first: it goes on, and b is woken to build on it.
    s.editing = false;
    assert_eq!(
        s.edit("c", &[(6, 7)]),
        [on("b", Yield, 6, 7), on("c", Resume, 6, 7)]
    );
    let (_, told) = s.last.iter().find(|(to, _)| to.0 == "b").unwrap();
    assert!(told.pushed && !told.waiting && !told.repeat, "{told:?}");
}

#[test]
fn a_pushed_branch_goes_ahead_of_a_session_that_waited_elsewhere_in_the_file() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 4)]);
    // b, still editing, waits behind a on lines 3–4 and also has 20–21.
    s.editing = true;
    assert_eq!(
        s.edit("b", &[(3, 4), (20, 21)]),
        [on("a", Continue, 3, 4), on("b", Yield, 3, 4)]
    );
    // c pushes on 20–21 while b still waits: CI lands c first, so c leads.
    s.editing = false;
    assert_eq!(
        s.edit("c", &[(20, 21)]),
        [
            (id("a"), Note, None),
            on("b", Yield, 20, 21),
            (id("c"), Note, None),
            on("c", Continue, 20, 21)
        ]
    );
}

#[test]
fn the_first_to_push_goes_first_and_editing_alone_orders_no_one() {
    let mut s = Scenario {
        editing: true,
        ..Scenario::default()
    };
    s.edit("a", &[(1, 10)]);
    // Both still editing: a note each, and no one waits.
    assert_eq!(s.edit("b", &[(5, 8)]), pair(Note));
    // b pushes first, though a edited first.
    s.editing = false;
    assert_eq!(
        s.edit("b", &[(5, 8)]),
        [on("a", Yield, 5, 8), on("b", Continue, 5, 8)]
    );
    // a pushes too, and still waits for b.
    assert_eq!(s.edit("a", &[(1, 10)]), []);
    // b edits again, so it is no longer pushed: a pushed meanwhile and leads.
    s.editing = true;
    assert_eq!(
        s.edit("b", &[(5, 8)]),
        [on("a", Resume, 5, 8), on("b", Yield, 5, 8)]
    );
}

#[test]
fn uncertain_lines_order_the_whole_file_until_they_line_up_again() {
    for unavailable in [true, false] {
        let mut s = Scenario::default();
        s.edit("a", &[(1, 10)]);
        s.edit("b", &[(1, 10)]);
        let uncertain = if unavailable {
            None
        } else {
            s.base = "other";
            Some(vec![lines(1, 10)])
        };
        // Unknown lines keep a's place on the whole file. On another base
        // its lines are new, so b, pushed before them, goes on.
        let order = if unavailable {
            file_order().to_vec()
        } else {
            vec![(id("a"), Yield, None), on("b", Resume, 1, 10)]
        };
        assert_eq!(s.snapshot("a", uncertain.clone()), order);
        assert!(s.snapshot("a", uncertain).is_empty());
        s.base = "main";
        // a's lines are new here too. b goes first, woken if it waited.
        let b = if unavailable { Resume } else { Continue };
        assert_eq!(
            s.edit("a", &[(1, 10)]),
            [on("a", Yield, 1, 10), on("b", b, 1, 10)]
        );
    }
}

#[test]
fn lines_that_cannot_be_compared_put_the_whole_file_in_line() {
    let mut s = Scenario {
        editing: true,
        ..Scenario::default()
    };
    s.snapshot("a", None);
    // Neither has pushed: both carry on, and the first to push goes first.
    assert_eq!(s.snapshot("b", None), pair(Note));
    s.editing = false;
    assert_eq!(
        s.snapshot("b", None),
        [(id("a"), Yield, None), (id("b"), Continue, None)]
    );
    assert_eq!(s.current("a"), [(id("a"), Yield, None)]);
    // b lands and leaves the file: a goes on.
    assert_eq!(s.expire("b"), [(id("a"), Resume, None)]);
    assert!(s.current("a").is_empty());
}

#[test]
fn generated_files_are_note_only_even_when_incomparable() {
    for path in ["Cargo.lock", "nested/package-lock.json", "generated/api.rs"] {
        let mut s = Scenario {
            coordinator: Coordinator::with_generated_paths(["generated/api.rs"]),
            path,
            ..Scenario::default()
        };
        s.edit("a", &[(1, 10)]);
        assert_eq!(s.edit("b", &[(1, 10)]), pair(Note));
        assert!(s.snapshot("b", None).is_empty());
        assert!(s.expire("a").is_empty());
        s.base = "other";
        assert_eq!(s.edit("a", &[(1, 10)]), pair(Note));
    }

    let mut ordinary = Scenario {
        path: "generated/api.rs",
        ..Scenario::default()
    };
    ordinary.edit("a", &[(1, 10)]);
    assert_eq!(
        ordinary.edit("b", &[(1, 10)]),
        [on("a", Continue, 1, 10), on("b", Yield, 1, 10)]
    );
}

#[test]
fn adjacent_ranges_with_different_leaders_clear_independently() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 5)]);
    s.edit("b", &[(6, 10)]);
    assert_eq!(
        s.edit("c", &[(1, 10)]),
        [
            on("a", Continue, 1, 5),
            on("b", Continue, 6, 10),
            on("c", Yield, 1, 5),
            on("c", Yield, 6, 10),
        ]
    );
    assert_eq!(s.expire("b"), [on("c", Resume, 6, 10)]);
    assert_eq!(s.expire("a"), [on("c", Resume, 1, 5)]);
}

#[test]
fn moving_off_the_disputed_lines_keeps_the_waiter_in_line() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 5)]);
    s.edit("b", &[(4, 10)]);
    // a still changes the file: b keeps its place, told nothing.
    assert!(s.edit("a", &[(1, 3)]).is_empty());
    // Lines a adds back are newer than b's: b goes first, and is woken to.
    assert_eq!(
        s.edit("a", &[(1, 5)]),
        [on("a", Yield, 4, 5), on("b", Resume, 4, 10)]
    );
}

#[test]
fn a_waiter_keeps_its_place_until_the_one_ahead_leaves_the_file() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 5)]);
    s.editing = true;
    s.edit("b", &[(4, 10)]);
    s.editing = false;
    assert!(s.edit("a", &[(1, 3)]).is_empty());
    // a's pushed branch comes back onto b's lines: b waited for it already.
    s.edit("a", &[(1, 5)]);
    let told: Vec<_> = s.last.iter().filter(|(to, _)| to.0 == "b").collect();
    assert!(told.iter().all(|(_, signal)| signal.repeat), "{told:?}");
    // a lands and leaves the file: b goes on.
    assert_eq!(s.snapshot("a", Some(vec![])), [on("b", Resume, 4, 5)]);
    s.edit("a", &[(1, 5)]);
    assert!(s.edit("a", &[(1, 3)]).is_empty());
    // Leaving from elsewhere in the file frees b just the same.
    assert_eq!(s.snapshot("a", Some(vec![])), [on("b", Resume, 4, 10)]);
}

#[test]
fn a_base_change_can_leave_one_group_and_join_another() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 5)]);
    s.edit("b", &[(1, 5)]);
    s.base = "other";
    s.edit("c", &[(1, 5)]);
    // On the other base a's lines are new: b, pushed before them, goes
    // first on the whole file, and c on lines 1–5.
    assert_eq!(
        s.edit("a", &[(1, 5)]),
        [
            (id("a"), Yield, None),
            on("a", Yield, 1, 5),
            (id("c"), Yield, None),
            on("b", Resume, 1, 5),
        ]
    );
    assert_eq!(s.expire("b"), [on("a", Yield, 1, 5), on("c", Resume, 1, 5)]);
    assert_eq!(s.expire("c"), [on("a", Resume, 1, 5)]);
}

fn snapshot(report: &str, paths: &[&str]) -> WorkingSet {
    let files = paths
        .iter()
        .map(|p| ((*p).into(), Some(vec![lines(1, 5)])))
        .collect();
    WorkingSet {
        pushed: true,
        ..working_set(report, "main", files)
    }
}

#[test]
fn omitting_one_path_preserves_the_order_on_another() {
    let mut c = Coordinator::default();
    let both = ["one", "two"];
    c.apply(&id("a"), 1, snapshot("1", &both));
    c.apply(&id("b"), 2, snapshot("2", &both));
    for (pos, paths, cleared) in [(3, &["two"][..], "one"), (4, &[][..], "two")] {
        let events = c.apply(&id("a"), pos, snapshot(&pos.to_string(), paths));
        assert_eq!(events.len(), 1);
        let (to, signal) = &events[0];
        assert_eq!(to, &id("b"));
        assert_eq!(signal.advice, Resume);
        assert_eq!(signal.path, cleared);
        assert_eq!(signal.lines, Some(lines(1, 5)));
    }
}

#[test]
fn replay_preserves_reversed_order_through_expiry_and_return() {
    // Rebuild the projection from each possible committed prefix, exactly
    // as a new writer catches up before applying its next live change.
    let steps = [
        ("z", Some((2, 2)), vec![]),
        (
            "a",
            Some((2, 2)),
            vec![on("a", Yield, 2, 2), on("z", Continue, 2, 2)],
        ),
        // z moves off a's line but stays in the file: a keeps waiting.
        ("z", Some((5, 5)), vec![]),
        (
            "z",
            Some((2, 5)),
            vec![on("z", Yield, 2, 2), on("a", Resume, 2, 2)],
        ),
        ("a", Some((2, 2)), vec![]),
        ("a", None, vec![on("z", Resume, 2, 2)]),
        (
            "a",
            Some((2, 2)),
            vec![on("a", Yield, 2, 2), on("z", Continue, 2, 2)],
        ),
        ("a", Some((6, 6)), vec![]),
    ];
    for prefix in 0..steps.len() {
        let mut s = Scenario::default();
        for (index, (name, range, expected)) in steps.iter().enumerate().take(prefix + 1) {
            let deliveries = match range {
                Some(range) => s.edit(name, &[*range]),
                None => s.expire(name),
            };
            if index == prefix {
                assert_eq!(&deliveries, expected, "after replaying {prefix} changes");
            }
        }
    }
}

const X: &str = "1111111111111111111111111111111111111111";
const Y: &str = "1111111111111111111111111111111111111112";

#[test]
fn copies_are_silent_even_for_unknown_disjoint_or_generated_coverage() {
    for path in ["src/lib.rs", "Cargo.lock"] {
        let mut s = Scenario {
            path,
            ..Scenario::default()
        };
        s.committed("a", X, Some(lines(1, 3)));
        for span in [Some(lines(1, 3)), Some(lines(7, 9)), None] {
            assert!(s.committed("b", X, span).is_empty());
            assert!(s.current("a").is_empty());
            assert!(s.current("b").is_empty());
        }
        s.base = "other";
        assert!(s.committed("b", X, Some(lines(1, 3))).is_empty());
        // A copy again, b no longer waits for a.
        let (met, first, copied) = if path == "Cargo.lock" {
            (pair(Note), Note, vec![])
        } else {
            (file_order(), Continue, vec![(id("b"), Resume, None)])
        };
        assert_eq!(s.committed("b", Y, Some(lines(1, 3))), met);
        assert_eq!(s.current("a"), [(id("a"), first, None)]);
        assert_eq!(s.committed("b", X, None), copied);
        assert!(s.current("a").is_empty());
    }
}

#[test]
fn losing_and_regaining_provenance_recalculates_unchanged_lines() {
    let mut s = Scenario::default();
    let span = Some(lines(5, 7));
    s.committed("a", X, span);
    assert!(s.committed("b", X, span).is_empty());
    let conflict = [on("a", Continue, 5, 7), on("b", Yield, 5, 7)];
    assert_eq!(s.edit("b", &[(5, 7)]), conflict);
    assert!(s.edit("b", &[(5, 7)]).is_empty());
    assert_eq!(s.committed("b", X, span), [on("b", Resume, 5, 7)]);
    assert!(s.current("b").is_empty());
    // Continuous coverage preserves the first reporter even when it is
    // the one to get dirty. Committing to another SHA keeps the dispute.
    assert_eq!(s.edit("a", &[(5, 7)]), conflict);
    assert!(s.committed("a", Y, span).is_empty());
    assert_eq!(s.current("b"), [on("b", Yield, 5, 7)]);
    assert_eq!(s.committed("a", X, span), [on("b", Resume, 5, 7)]);
    assert!(s.expire("a").is_empty());
}

#[test]
fn shared_unknown_ranges_never_hide_an_independent_order() {
    let mut s = Scenario::default();
    s.committed("a", X, None);
    assert!(s.committed("b", X, None).is_empty());
    assert_eq!(
        s.snapshot("c", None),
        [
            (id("a"), Continue, None),
            (id("b"), Continue, None),
            (id("c"), Yield, None)
        ]
    );
    assert_eq!(s.current("b"), [(id("b"), Continue, None)]);
    assert!(s.expire("c").is_empty());
    assert!(s.current("a").is_empty());
    assert_eq!(s.snapshot("b", None), file_order());
    assert!(s.snapshot("a", None).is_empty());
    assert_eq!(s.current("b"), [(id("b"), Yield, None)]);
}

#[test]
fn independent_leader_leaving_resumes_all_remaining_copies() {
    let mut s = Scenario::default();
    let span = Some(lines(1, 4));
    s.committed("z", Y, span);
    assert_eq!(
        s.committed("a", X, span),
        [on("a", Yield, 1, 4), on("z", Continue, 1, 4)]
    );
    assert_eq!(s.committed("b", X, span), [on("b", Yield, 1, 4)]);
    assert_eq!(s.current("z"), [on("z", Continue, 1, 4)]);
    assert_eq!(
        s.expire("z"),
        [on("a", Resume, 1, 4), on("b", Resume, 1, 4)]
    );
    for name in ["z", "a", "b"] {
        assert!(s.current(name).is_empty());
    }
}

#[test]
fn two_copies_still_compete_independently_with_later_work() {
    let mut s = Scenario::default();
    s.committed("a", X, Some(lines(1, 6)));
    s.committed("b", X, Some(lines(3, 8)));
    assert_eq!(
        s.edit("c", &[(1, 8)]),
        [
            on("a", Continue, 1, 6),
            on("b", Continue, 3, 8),
            on("c", Yield, 1, 6),
            on("c", Yield, 7, 8)
        ]
    );
    assert_eq!(s.current("b"), [on("b", Continue, 3, 8)]);
    assert_eq!(s.current("c"), [on("c", Yield, 1, 6), on("c", Yield, 7, 8)]);
    assert_eq!(s.expire("a"), [on("c", Resume, 1, 2), on("c", Yield, 3, 6)]);
    assert_eq!(s.current("c"), [on("c", Yield, 3, 8)]);
    assert_eq!(s.expire("b"), [on("c", Resume, 3, 8)]);
}

#[test]
fn a_later_copy_yields_only_to_earlier_independent_work() {
    let mut s = Scenario::default();
    let span = Some(lines(1, 5));
    s.committed("a", X, span);
    s.committed("b", Y, span);
    assert_eq!(s.committed("c", X, span), [on("c", Yield, 1, 5)]);
    assert_eq!(s.current("a"), [on("a", Continue, 1, 5)]);
    assert_eq!(s.current("b"), [on("b", Yield, 1, 5)]);
    assert_eq!(s.current("c"), [on("c", Yield, 1, 5)]);
    assert_eq!(s.expire("b"), [on("c", Resume, 1, 5)]);
    assert!(s.current("a").is_empty());
    assert!(s.current("c").is_empty());
}

#[test]
fn current_view_is_live_and_never_changes_future_order() {
    let mut s = Scenario::default();
    assert!(s.current("other").is_empty());
    s.edit("b", &[(3, 5)]);
    s.edit("a", &[(1, 5)]);
    s.edit("b", &[(1, 5)]);
    for _ in 0..2 {
        assert_eq!(
            s.current("a"),
            [on("a", Continue, 1, 2), on("a", Yield, 3, 5)]
        );
        assert_eq!(
            s.current("b"),
            [on("b", Yield, 1, 2), on("b", Continue, 3, 5)]
        );
    }
    assert_eq!(s.expire("b"), [on("a", Resume, 3, 5)]);
    assert!(s.current("a").is_empty());
    assert!(s.current("b").is_empty());
}

#[test]
fn shared_history_is_scoped_to_the_same_path_in_each_snapshot() {
    let mut c = Coordinator::default();
    let mut first = snapshot("1", &["shared", "dirty", "different"]);
    for path in first.files.keys() {
        first.origins.insert(path.clone(), X.into());
    }
    let mut other = snapshot("2", &["shared", "dirty", "different"]);
    other.origins.insert("shared".into(), X.into());
    other.origins.insert("different".into(), Y.into());
    c.apply(&id("a"), 1, first);
    let events = c.apply(&id("b"), 2, other);
    for (name, advice) in [("a", Continue), ("b", Yield)] {
        let view = c.current(&id(name));
        let paths: Vec<_> = view.iter().map(|s| (s.path.as_str(), s.advice)).collect();
        assert_eq!(paths, [("different", advice), ("dirty", advice)]);
        let delivered: Vec<_> = events
            .iter()
            .filter(|(who, _)| who == &id(name))
            .map(|(_, s)| (s.path.as_str(), s.advice))
            .collect();
        assert_eq!(delivered, paths);
    }
}

#[test]
fn removing_provenance_restores_notes_without_reordering_independent_ranges() {
    let mut s = Scenario::default();
    s.committed("a", X, Some(lines(1, 2)));
    s.committed("b", X, Some(lines(4, 5)));
    s.edit("c", &[(1, 5)]);
    assert_eq!(s.edit("a", &[(1, 2)]), pair(Note));
    assert_eq!(s.current("c"), [on("c", Yield, 1, 2), on("c", Yield, 4, 5)]);
    assert_eq!(
        s.current("a"),
        [(id("a"), Note, None), on("a", Continue, 1, 2)]
    );
    assert!(s.committed("a", X, Some(lines(1, 2))).is_empty());
    assert_eq!(s.current("a"), [on("a", Continue, 1, 2)]);
    assert_eq!(s.expire("a"), [on("c", Resume, 1, 2)]);
    assert_eq!(s.current("c"), [on("c", Yield, 4, 5)]);
}

#[test]
fn an_origin_change_can_move_a_waiter_between_two_groups() {
    let mut s = Scenario::default();
    let span = Some(lines(1, 8));
    s.committed("a", X, span);
    s.committed("b", Y, span);
    s.committed("c", Y, span);
    // B waited behind A; sharing A's commit, it goes on and is woken.
    assert_eq!(s.committed("b", X, span), [on("b", Resume, 1, 8)]);
    assert_eq!(s.current("a"), [on("a", Continue, 1, 8)]);
    assert_eq!(s.current("b"), [on("b", Continue, 1, 8)]);
    assert_eq!(s.current("c"), [on("c", Yield, 1, 8)]);
    assert_eq!(s.committed("c", X, span), [on("c", Resume, 1, 8)]);
    for name in ["a", "b", "c"] {
        assert!(s.current(name).is_empty());
    }
}

#[test]
fn yields_name_the_leader_only_when_it_reported_a_name() {
    let mut c = Coordinator::default();
    let named = |name: Option<&str>, report| WorkingSet {
        session_name: name.map(Into::into),
        ..snapshot(report, &["src/lib.rs"])
    };
    c.apply(&id("first"), 1, named(Some("Expiry"), "1"));
    let signals = c.apply(&id("second"), 2, named(None, "2"));
    let leader = |to: &str| {
        signals
            .iter()
            .find(|(id, _)| id.0 == to)
            .map(|(_, s)| (s.advice, s.other.clone()))
    };
    // The name is the session key's word. Continue names nobody.
    assert_eq!(leader("second"), Some((Yield, Some("expiry".into()))));
    assert_eq!(leader("first"), Some((Continue, None)));
    assert_eq!(c.current(&id("second"))[0].other.as_deref(), Some("expiry"));

    // An unnamed leader stays unnamed, and the name leaves with its session.
    c.expire(&id("first"), 3, ReportId("3".into()));
    let signals = c.apply(&id("third"), 4, named(Some("late"), "4"));
    assert!(
        signals.iter().all(|(_, s)| s.other.is_none()),
        "{signals:?}"
    );
}

#[test]
fn a_yield_names_the_leaders_branch_and_wakes_once_per_leader_and_path() {
    let mut coordinator = Coordinator::default();
    let work = |report: &str, ranges: &[(u32, u32)], branch: &str| WorkingSet {
        branch: Some(branch.into()),
        session_name: Some(branch.replace('/', "-")),
        files: [(
            "src/lib.rs".into(),
            Some(ranges.iter().map(|&(s, e)| lines(s, e)).collect()),
        )]
        .into(),
        ..snapshot(report, &[])
    };
    let yields = |told: &[(SessionId, Signal)]| -> Vec<Signal> {
        told.iter()
            .filter(|(to, s)| *to == id("b") && s.advice == Yield)
            .map(|(_, s)| s.clone())
            .collect()
    };
    coordinator.apply(&id("a"), 1, work("1", &[(1, 20)], "alice/drafts"));
    let told = yields(&coordinator.apply(&id("b"), 2, work("2", &[(2, 3)], "bob/pinned")));
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].branch.as_deref(), Some("alice/drafts"));
    assert_eq!(told[0].other.as_deref(), Some("alice-drafts"));
    assert!(!told[0].repeat);

    // b meets the same leader on more lines of the file: the advice
    // updates without waking b again.
    let more = work("3", &[(2, 3), (10, 12)], "bob/pinned");
    let told = yields(&coordinator.apply(&id("b"), 3, more));
    assert!(
        !told.is_empty() && told.iter().all(|s| s.repeat),
        "{told:?}"
    );

    // Once both leave, a later yield to a wakes again.
    coordinator.apply(&id("a"), 4, snapshot("4", &[]));
    coordinator.apply(&id("b"), 5, snapshot("5", &[]));
    coordinator.apply(&id("a"), 6, work("6", &[(1, 20)], "alice/drafts"));
    let told = yields(&coordinator.apply(&id("b"), 7, work("7", &[(2, 4)], "bob/pinned")));
    assert!(told.iter().any(|s| !s.repeat), "{told:?}");
}

#[test]
fn a_branch_built_on_another_rebases_onto_it_when_it_changes() {
    let commit = |c: char| c.to_string().repeat(40);
    let work = |report: &str, origin: char, commits: &[char]| WorkingSet {
        origins: [("src/lib.rs".into(), commit(origin))].into(),
        commits: commits.iter().map(|&c| commit(c)).collect(),
        files: [("src/lib.rs".into(), Some(vec![lines(1, 9)]))].into(),
        pushed: true,
        ..snapshot(report, &[])
    };
    let mut coordinator = Coordinator::default();
    coordinator.apply(&id("drafts"), 1, work("1", 'a', &['a']));
    // revisions holds drafts' commit and changes the file on top of it.
    let told = coordinator.apply(&id("revisions"), 2, work("2", 'b', &['b', 'a']));
    assert!(told.iter().all(|(_, s)| s.advice != Yield), "{told:?}");

    // drafts is rebased and pushed again, after revisions pushed: revisions
    // holds a stale copy, so drafts still goes first and revisions rebases.
    let told = coordinator.apply(&id("drafts"), 3, work("3", 'c', &['c']));
    let yields: Vec<_> = told.iter().filter(|(_, s)| s.advice == Yield).collect();
    assert_eq!(yields.len(), 1, "{told:?}");
    let (to, signal) = yields[0];
    assert_eq!(to, &id("revisions"));
    assert!(signal.rebase && !signal.repeat, "{signal:?}");

    // Rebased onto the new drafts, revisions builds on it again.
    let told = coordinator.apply(&id("revisions"), 4, work("4", 'd', &['d', 'c']));
    assert!(told.iter().all(|(_, s)| s.advice != Yield), "{told:?}");
}

#[test]
fn sessions_in_one_checkout_wait_for_others_but_never_for_each_other() {
    let mut coordinator = Coordinator::default();
    let mut position = 0;
    let mut report = |name: &str, checkout: char, start, commits: &[&str], pushed| {
        position += 1;
        let files = [("p.rs".to_owned(), Some(vec![lines(start, start + 5)]))];
        let work = WorkingSet {
            pushed,
            commits: commits.iter().map(|c| (*c).to_owned()).collect(),
            checkout: Some(checkout.to_string().repeat(32)),
            ..working_set(&position.to_string(), "main", files.into())
        };
        let told = coordinator.apply(&id(name), position, work);
        told.into_iter()
            .map(|(to, signal)| (to.0, signal.advice))
            .collect::<Vec<_>>()
    };
    // Each step reaches the service as one report from each, never at once:
    // editing, committing, pushing, amending and editing on.
    for (commits, pushed) in [
        (&[][..], false),
        (&["one"], false),
        (&["one"], true),
        (&["two"], false),
        (&["two"], true),
        (&["two"], false),
    ] {
        assert_eq!(report("a", 'c', 1, commits, pushed), []);
        assert_eq!(report("b", 'c', 1, commits, pushed), []);
    }
    // Another checkout that pushes the same lines goes ahead of both, and
    // both go on once it leaves them.
    let ahead = report("z", 'd', 1, &["three"], true);
    let to = |name: &str, advice| (name.to_owned(), advice);
    assert!(
        ahead.contains(&to("a", Yield)) && ahead.contains(&to("b", Yield)),
        "{ahead:?}"
    );
    let mut left = coordinator.expire(&id("z"), 100, ReportId("100".into()));
    left.retain(|(_, signal)| signal.advice == Resume);
    assert_eq!(left.len(), 2, "{left:?}");
}
