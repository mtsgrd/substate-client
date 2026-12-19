use super::*;
use Order::*;

const PATH: &str = "src/common.rs";

fn lines(start: u32, end: u32) -> Lines {
    Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    }
}

fn member(id: &str, ranges: &[(u32, u32)]) -> Member {
    Member {
        id: id.into(),
        person: PersonId(format!("private-person-{id}")),
        label: None,
        base: "comparison-commit".into(),
        files: BTreeMap::from([(
            PATH.into(),
            Some(ranges.iter().map(|&(s, e)| lines(s, e)).collect()),
        )]),
        expires_at: 10 * PRECEDENCE_SECONDS,
    }
}

fn work(id: &str) -> Member {
    member(id, &[(1, 10)])
}

fn board() -> Board {
    let mut board = Board::default();
    board.sync(0, vec![work("a")]);
    board.sync(1, vec![work("a"), work("b")]);
    board
}

fn one(board: &Board, now: u64, id: &str) -> Overlap {
    let mut found = board.matches(now, id);
    assert_eq!(found.len(), 1);
    found.pop().unwrap()
}

fn ranges(board: &Board, now: u64, id: &str) -> Vec<(Lines, Order)> {
    board
        .matches(now, id)
        .into_iter()
        .map(|m| (m.lines.unwrap(), m.order))
        .collect()
}

#[test]
fn only_distinct_people_see_shared_locations_and_the_opted_in_label() {
    let mut board = Board::default();
    let mut a = member("viewer", &[(2, 7)]);
    a.label = Some("public alias".into());
    let mut duplicate = work("same-owner");
    duplicate.person = a.person.clone();
    let mut peer = member("hidden-consent", &[(1, 3), (6, 12)]);
    peer.files.insert("private/unrelated".into(), None);
    board.sync(
        1,
        vec![a.clone(), duplicate, member("disjoint", &[(8, 20)])],
    );
    assert!(board.matches(1, "viewer").is_empty());
    assert!(board.matches(1, "unknown").is_empty());
    board.sync(2, vec![peer, a]);
    let found = board.matches(2, "viewer");
    assert_eq!(
        ranges(&board, 2, "viewer"),
        [(lines(2, 3), YouFirst), (lines(6, 7), YouFirst)]
    );
    assert!(found.iter().all(|m| m.label.is_none() && m.path == PATH));
    assert_eq!(found[0].handle, found[1].handle);
    let response = serde_json::to_string(&found).unwrap();
    for hidden in [
        "hidden-consent",
        "private",
        "comparison-commit",
        "public alias",
    ] {
        assert!(!response.contains(hidden));
    }
    let reverse = board.matches(2, "hidden-consent");
    assert!(
        reverse
            .iter()
            .all(|m| m.label.as_deref() == Some("public alias") && m.order == OtherFirst)
    );
}

#[test]
fn incomparable_evidence_discloses_neither_ranges_nor_priority() {
    let mut board = board();
    let mut peer = member("b", &[(200, 210)]);
    assert!(board.matches(1, "a")[0].lines.is_some());
    board.sync(2, vec![work("a"), peer.clone()]);
    assert!(board.matches(2, "a").is_empty());
    for base in ["different-commit", ""] {
        peer.base = base.into();
        board.sync(3, vec![work("a"), peer.clone()]);
        let m = one(&board, 3, "a");
        assert_eq!((m.lines, m.order), (None, Uncertain));
    }
    peer.base = work("a").base;
    peer.files.insert(PATH.into(), None);
    board.sync(4, vec![work("a"), peer]);
    let m = one(&board, 4, "b");
    assert_eq!((m.lines, m.order), (None, Uncertain));
    let mut a = work("a");
    a.base.clear();
    let mut b = work("b");
    b.base.clear();
    board.sync(5, vec![a, b]);
    assert_eq!(one(&board, 5, "a").lines, None);
}

#[test]
fn first_active_coverage_is_per_line_and_rejoining_lines_start_fresh() {
    let mut board = Board::default();
    let early = member("a", &[(1, 4)]);
    board.sync(1, vec![early.clone()]);
    board.sync(2, vec![work("b"), early]);
    board.sync(3, vec![work("a"), work("b")]);
    assert_eq!(
        ranges(&board, 3, "a"),
        [(lines(1, 4), YouFirst), (lines(5, 10), OtherFirst)]
    );
    let middle = member("b", &[(1, 6), (9, 10)]);
    board.sync(4, vec![work("a"), middle]);
    board.sync(5, vec![work("b"), work("a")]);
    assert_eq!(
        ranges(&board, 5, "b"),
        [
            (lines(1, 4), OtherFirst),
            (lines(5, 6), YouFirst),
            (lines(7, 8), OtherFirst),
            (lines(9, 10), YouFirst),
        ]
    );
    let mut a = work("a");
    a.base = "other".into();
    board.sync(6, vec![a, work("b")]);
    assert_eq!(one(&board, 6, "b").order, Uncertain);
    board.sync(7, vec![work("a"), work("b")]);
    assert_eq!(ranges(&board, 7, "b"), [(lines(1, 10), YouFirst)]);
}

#[test]
fn one_snapshot_cannot_establish_priority_by_input_or_identity_order() {
    let mut board = Board::default();
    let max = u32::MAX;
    let a = member("a", &[(max, max), (1, 3), (2, 5)]);
    let z = member("z", &[(3, max)]);
    board.sync(10, vec![z.clone(), a.clone()]);
    let expected = [(lines(3, 5), Uncertain), (lines(max, max), Uncertain)];
    assert_eq!(ranges(&board, 10, "a"), expected);
    board.sync(10, vec![a, z]);
    assert_eq!(ranges(&board, 10, "z"), expected);
    board.sync(10, vec![work("a"), work("z"), work("third")]);
    assert!(
        board
            .matches(10, "third")
            .iter()
            .all(|m| m.order != YouFirst)
    );
}

#[test]
fn renewal_never_extends_priority_or_backdates_a_new_window() {
    let mut board = board();
    let end = PRECEDENCE_SECONDS;
    for now in [1, end / 2, end - 1] {
        board.sync(now, vec![work("b"), work("a")]);
        let m = one(&board, now, "a");
        assert_eq!((m.order, m.expires_in), (YouFirst, end - now));
    }
    assert_eq!(one(&board, end, "a").order, OtherFirst);
    assert_eq!(one(&board, end + 1, "a").order, Uncertain);
    board.sync(end + 2, vec![work("b"), work("a")]);
    assert_eq!(one(&board, end + 2, "b").order, Uncertain);
    board.sync(end + 3, vec![work("a"), work("c")]);
    assert_eq!(one(&board, end + 3, "c").order, YouFirst);
    board.sync(2 * end, vec![work("a"), work("c")]);
    assert_eq!(one(&board, 2 * end, "c").order, YouFirst);
}

#[test]
fn new_sessions_share_one_person_budget_and_cannot_reset_it() {
    let mut board = board();
    let mut extra = work("replacement");
    extra.person = work("a").person;
    let end = PRECEDENCE_SECONDS;
    board.sync(end - 3, vec![work("a"), extra.clone()]);
    board.sync(end - 2, vec![extra.clone(), work("late")]);
    let m = one(&board, end - 1, "replacement");
    assert_eq!((m.order, m.expires_in), (YouFirst, 1));
    board.sync(end, vec![extra.clone(), work("late")]);
    assert_eq!(one(&board, end, "late").order, YouFirst);
    board.sync(end + 1, vec![]);
    assert!(board.matches(end + 1, "late").is_empty());
    board.sync(end + 2, vec![extra.clone()]);
    board.sync(end + 3, vec![extra, work("newcomer")]);
    assert_eq!(one(&board, end + 3, "newcomer").order, YouFirst);
}

#[test]
fn leaving_or_replacing_the_only_consent_ends_priority_immediately() {
    for leave in [true, false] {
        let mut board = board();
        if leave {
            board.sync(2, vec![]);
        }
        let mut next = work("rotated");
        next.person = work("a").person;
        board.sync(3, vec![next.clone()]);
        board.sync(4, vec![next, work("c")]);
        assert!(board.matches(4, "a").is_empty());
        assert_eq!(one(&board, 4, "rotated").order, OtherFirst);
    }
}

#[test]
fn handles_are_scoped_to_the_consent_pair_direction_and_upstream() {
    let mut first = board();
    let mut second = board();
    let original = one(&first, 1, "a").handle;
    assert_ne!(original, one(&first, 1, "b").handle);
    assert_ne!(original, one(&second, 1, "a").handle);
    assert_eq!(second.mute(1, "a", &original), None);
    assert_eq!(first.mute(1, "b", &original), None);
    let mut extra = work("a2");
    extra.person = work("a").person;
    first.sync(2, vec![work("b"), extra, work("a")]);
    assert_eq!(one(&first, 2, "a").handle, original);
    assert_ne!(one(&first, 2, "a2").handle, original);
    assert_eq!(first.mute(2, "a2", &original), None);
    first.sync(3, vec![work("a")]);
    first.sync(4, vec![work("a"), work("b")]);
    assert_ne!(one(&first, 4, "a").handle, original);
    assert_eq!(first.mute(4, "a", &original), None);
}

#[test]
fn muting_a_live_match_protects_both_people_across_consents() {
    let mut board = board();
    let handle = one(&board, 1, "a").handle;
    assert_eq!(board.mute(1, "a", "unknown"), None);
    assert_eq!(board.mute(1, "a", &handle), Some(work("b").person));
    assert_eq!(board.mute(1, "a", &handle), None);
    assert!(board.matches(1, "b").is_empty());
    let mut other = work("b2");
    other.person = work("b").person;
    board.sync(2, vec![work("a"), other.clone()]);
    assert!(board.matches(2, "a").is_empty());
    board.sync(3, vec![work("a"), other, work("c")]);
    assert_eq!(board.matches(3, "c").len(), 2);
    assert_eq!(board.matches(3, "a").len(), 1);
    board.sync(4, vec![]);
    board.sync(4 + PRECEDENCE_SECONDS, vec![]);
    assert!(board.muted.is_empty());
    assert!(board.windows.is_empty());
}

#[test]
fn a_handle_cannot_resolve_when_the_overlap_is_gone() {
    let mut board = board();
    let handle = one(&board, 1, "a").handle;
    board.sync(2, vec![work("a"), member("b", &[(11, 14)])]);
    assert_eq!(board.mute(2, "a", &handle), None);
    assert!(board.muted.is_empty());
    board.sync(3, vec![work("b")]);
    assert_eq!(board.mute(3, "a", &handle), None);
    assert!(board.matches(3, "a").is_empty());
}

#[test]
fn either_expiry_hides_matches_immediately_and_reused_ids_have_no_stale_rank() {
    let mut board = board();
    let mut a = work("a");
    a.expires_at = 9;
    board.sync(3, vec![a, work("b")]);
    let found = one(&board, 8, "b");
    assert_eq!((found.order, found.expires_in), (OtherFirst, 1));
    for id in ["a", "b"] {
        assert!(board.matches(9, id).is_empty());
    }
    assert_eq!(board.mute(9, "b", &found.handle), None);
    board.sync(10, vec![work("a"), work("b")]);
    let fresh = one(&board, 10, "b");
    assert_ne!(fresh.handle, found.handle);
    assert_eq!(fresh.order, YouFirst);
    assert_eq!(board.mute(10, "b", &found.handle), None);
}

#[test]
fn priority_and_opt_in_expiry_are_safe_at_clock_boundaries() {
    let mut board = Board::default();
    let mut a = work("a");
    let mut b = work("b");
    a.expires_at = u64::MAX;
    b.expires_at = u64::MAX;
    board.sync(u64::MAX - 3, vec![a.clone()]);
    board.sync(u64::MAX - 2, vec![a, b]);
    assert_eq!(one(&board, u64::MAX - 1, "a").expires_in, 1);
    assert_eq!(one(&board, 1, "a").expires_in, 2);
    assert!(board.matches(u64::MAX, "a").is_empty());
}

#[test]
fn excessive_coverage_and_churn_do_not_accumulate_a_directory() {
    let mut board = Board::default();
    let mut fragmented = work("fragmented");
    let runs = (1..=MAX_EDGES as u32)
        .map(|n| lines(n * 2, n * 2))
        .collect();
    fragmented.files.insert(PATH.into(), Some(runs));
    board.sync(0, vec![work("a"), fragmented]);
    assert!(board.matches(0, "a").is_empty());
    for batch in 0..=MAX_PEOPLE / MAX_MEMBERS {
        let crowd = (0..=MAX_MEMBERS)
            .map(|i| work(&format!("{batch}-{i}")))
            .collect();
        board.sync(1, crowd);
        if batch == 0 {
            assert_eq!(board.active.len(), MAX_MEMBERS);
            assert_eq!(board.matches(1, "0-0").len(), MAX_MATCHES);
        }
        assert!(board.windows.len() <= MAX_PEOPLE);
    }
    board.sync(2 * PRECEDENCE_SECONDS + 2, vec![]);
    assert!(board.active.is_empty());
    assert!(board.windows.is_empty());
}

#[test]
fn unchanged_lines_do_not_regain_priority_after_two_minutes_plus_cooldown() {
    let mut board = board();
    let cycle = 2 * PRECEDENCE_SECONDS;
    for now in [cycle, cycle + 1, 2 * cycle, 2 * cycle + 1] {
        board.sync(now, vec![work("b"), work("a")]);
        assert_eq!(ranges(&board, now, "a"), [(lines(1, 10), Uncertain)]);
        assert_eq!(ranges(&board, now, "b"), [(lines(1, 10), Uncertain)]);
    }
    // A genuinely new range can start a fresh window. It cannot grant
    // priority on older lines, including ones from a different session.
    let now = 2 * cycle + PRECEDENCE_SECONDS + 1;
    let a = member("a", &[(1, 12)]);
    board.sync(now, vec![a.clone(), work("b")]);
    board.sync(now + 1, vec![a, member("b", &[(1, 12)])]);
    assert_eq!(
        ranges(&board, now + 1, "a"),
        [(lines(1, 10), Uncertain), (lines(11, 12), YouFirst),]
    );
}

#[test]
fn continuing_consents_keep_mutes_beyond_multiple_cooldowns() {
    let mut board = board();
    let handle = one(&board, 1, "a").handle;
    board.mute(1, "a", &handle).unwrap();
    let cycle = 2 * PRECEDENCE_SECONDS;
    for now in [cycle, cycle + 1, 2 * cycle, 3 * cycle] {
        board.sync(now, vec![work("a"), work("b")]);
        assert!(board.matches(now, "a").is_empty());
        assert!(board.matches(now, "b").is_empty());
    }
    let mut quiet = work("a");
    quiet.files.clear();
    board.sync(3 * cycle + 1, vec![quiet, work("b")]);
    board.sync(4 * cycle, vec![work("a"), work("b")]);
    assert!(board.matches(4 * cycle, "b").is_empty());
}

#[test]
fn replacing_a_long_lived_consent_cannot_renew_unchanged_priority() {
    let mut board = board();
    let now = PRECEDENCE_SECONDS * 3;
    let mut next = work("next");
    next.person = work("a").person;
    board.sync(now, vec![work("b"), next.clone()]);
    assert_eq!(one(&board, now, "next").order, Uncertain);
    board.sync(now + 1, vec![next, work("late")]);
    assert_eq!(one(&board, now + 1, "late").order, YouFirst);
}
