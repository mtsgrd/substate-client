//! Exercise the delivery boundary with the same coalescing as the server.
use super::*;
use substate_protocol::delivery::coalesce;

fn pending(events: Vec<(SessionId, Signal)>, name: &str) -> Vec<(u64, Advice, Option<Lines>)> {
    let inbox = events
        .into_iter()
        .filter_map(|(to, signal)| (to.0 == name).then_some(signal))
        .collect();
    coalesce(inbox)
        .into_iter()
        .map(|s| (s.position, s.advice, s.lines))
        .collect()
}

#[test]
fn reconnect_after_a_third_orders_the_whole_file_preserves_partial_clearance() {
    for unknown in [true, false] {
        let mut c = Coordinator::default();
        let initial = |report| snapshot(report, &["file"]);
        c.apply(&id("first"), 1, initial("1"));
        let mut events = c.apply(&id("waiter"), 2, initial("2"));
        let mut third = initial("3");
        if unknown {
            third.files.insert("file".into(), None);
        } else {
            third.base = "other".into();
        }
        let warning = c.apply(&id("third"), 3, third.clone());
        assert_eq!(pending(warning.clone(), "third"), [(3, Yield, None)]);
        events.extend(warning);
        assert_eq!(
            pending(events.clone(), "first"),
            [(3, Continue, None), (3, Continue, Some(lines(1, 5)))]
        );
        third.report = ReportId("4".into());
        assert!(c.apply(&id("third"), 4, third).is_empty());
        let mut shrink = initial("5");
        shrink.files.insert("file".into(), Some(vec![lines(2, 4)]));
        events.extend(c.apply(&id("first"), 5, shrink));
        // First still changes the file: the waiter keeps its place.
        assert_eq!(pending(events, "waiter"), [(3, Yield, Some(lines(1, 5)))]);
    }
}

#[test]
fn a_base_switch_puts_the_switcher_behind_those_pushed_before_its_lines() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 6)]);
    s.edit("b", &[(1, 10)]);
    s.edit("c", &[(4, 10)]);
    // On the other base A's lines are new: B, pushed before them, goes
    // first on the whole file and goes on across all its lines, and C
    // still waits for B on 4–10. Both parts must survive replay.
    s.base = "other";
    assert_eq!(
        s.edit("a", &[(1, 6)]),
        [
            (id("a"), Yield, None),
            on("c", Yield, 4, 10),
            on("b", Resume, 1, 10),
        ]
    );
    assert!(s.expire("a").is_empty());
    assert_eq!(s.expire("b"), [on("c", Resume, 4, 10)]);
}

#[test]
fn shared_origins_limit_the_refresh_to_recipients_of_a_new_warning() {
    let mut s = Scenario::default();
    s.committed("a", X, Some(lines(1, 5)));
    s.edit("b", &[(2, 4)]);
    // The third session shares A's commit, and its lines are unknown. B,
    // pushed before it, goes first on the whole file: C waits, and B is
    // told its order on 2–4 again. A must stay asleep.
    s.coordinator.take_tally();
    assert_eq!(
        s.committed("c", X, None),
        [on("b", Yield, 2, 4), (id("c"), Yield, None)]
    );
    assert_eq!(s.coordinator.take_tally().decisions, 2);
    // Losing the common origin opens a new encounter with A alone.
    assert_eq!(
        s.snapshot("c", None),
        [
            (id("a"), Continue, None),
            on("a", Continue, 2, 4),
            (id("c"), Yield, None)
        ]
    );
    assert!(s.expire("c").is_empty());
    assert_eq!(s.expire("a"), [on("b", Resume, 2, 4)]);
}

#[test]
fn repeated_leader_expiry_and_reconnect_keep_one_order_without_extra_wakes() {
    let mut s = Scenario::default();
    let sessions: Vec<_> = (0..32).map(|i| format!("session-{i:02}")).collect();
    let span = [(1, 8)];
    for name in &sessions {
        s.edit(name, &span);
    }
    for i in 0..3 * sessions.len() {
        let leaving = &sessions[i % sessions.len()];
        let next = &sessions[(i + 1) % sessions.len()];
        // Compare every recipient in session ID order, even after the
        // leader wraps around and the service order differs.
        let expected: Vec<_> = sessions
            .iter()
            .filter(|name| *name != leaving)
            .map(|name| on(name, if name == next { Resume } else { Yield }, 1, 8))
            .collect();
        assert_eq!(s.expire(leaving), expected);
        assert!(s.expire(leaving).is_empty());
        assert!(s.current(leaving).is_empty());

        assert_eq!(s.edit(leaving, &span), [on(leaving, Yield, 1, 8)]);
        assert_eq!(s.current(next), [on(next, Continue, 1, 8)]);
        assert!(s.edit(leaving, &[(4, 8), (1, 5)]).is_empty());
        assert!(s.edit(next, &span).is_empty());
    }
    // Withdrawing all other waiters does not disturb the last one.
    for name in &sessions[2..] {
        assert!(s.expire(name).is_empty());
    }
    assert_eq!(s.expire(&sessions[0]), [on(&sessions[1], Resume, 1, 8)]);
    assert!(s.current(&sessions[1]).is_empty());
}

#[test]
fn a_new_waiter_only_alerts_the_leader_on_newly_contested_lines() {
    let mut s = Scenario::default();
    s.edit("a", &[(1, 10)]);
    s.edit("b", &[(3, 7)]);
    assert_eq!(
        s.edit("c", &[(1, 9)]),
        [
            on("a", Continue, 1, 2),
            on("a", Continue, 8, 9),
            on("c", Yield, 1, 9),
        ]
    );
    // Moving away and back starts a fresh yield, without disturbing A or B.
    assert!(s.edit("c", &[(1, 2), (8, 9)]).is_empty());
    assert_eq!(s.edit("c", &[(1, 9)]), [on("c", Yield, 3, 7)]);
    assert_eq!(s.current("a"), [on("a", Continue, 1, 9)]);
    assert_eq!(
        s.expire("a"),
        [
            on("b", Resume, 3, 7),
            on("c", Resume, 1, 2),
            on("c", Yield, 3, 7),
            on("c", Resume, 8, 9),
        ]
    );
    assert_eq!(s.expire("b"), [on("c", Resume, 3, 7)]);
}

#[test]
fn unknown_lines_wake_each_newcomer_once_until_the_last_peer_leaves() {
    let mut s = Scenario::default();
    s.snapshot("a", None);
    assert_eq!(s.snapshot("b", None), file_order());
    for _ in 0..3 {
        s.coordinator.take_tally();
        assert_eq!(s.snapshot("c", None), [(id("c"), Yield, None)]);
        assert_eq!(s.coordinator.take_tally().decisions, 1);
        assert!(s.expire("c").is_empty());
    }
    assert_eq!(s.current("a"), [(id("a"), Continue, None)]);
    assert!(s.expire("b").is_empty());
    assert!(s.current("a").is_empty());
    assert_eq!(s.snapshot("b", None), file_order());
}

#[test]
fn switching_base_hands_the_whole_file_to_the_next_one_pushed() {
    let mut c = Coordinator::default();
    let mut events = Vec::new();
    for (position, name) in [(1, "a"), (2, "b"), (3, "c"), (4, "d"), (5, "a")] {
        let mut work = snapshot(&position.to_string(), &["file"]);
        if position > 2 {
            work.base = format!("other-{position}");
        }
        let next = c.apply(&id(name), position, work);
        if position == 4 {
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].0, id("d"));
        }
        events.extend(next);
    }
    // a's lines are new on its base: b goes on, and the rest wait for it.
    assert_eq!(pending(events.clone(), "a"), [(5, Yield, None)]);
    assert_eq!(pending(events, "b"), [(5, Resume, Some(lines(1, 5)))]);
}

#[test]
fn the_same_line_thirty_snapshot_has_two_possible_owners() {
    // At 84 the latest versions, writers, and line ranges are identical.
    // Only the ordered report at 83 tells us whether Alice kept line 30.
    for (middle, alice, bob) in [((9, 40), Continue, Yield), ((10, 29), Yield, Continue)] {
        let mut replay = Scenario {
            position: 80,
            ..Scenario::default()
        };
        replay.edit("alice", &[(10, 40)]);
        replay.edit("bob", &[(30, 60)]);
        assert_eq!(replay.current("alice"), [on("alice", Continue, 30, 40)]);
        replay.edit("alice", &[middle]);
        replay.edit("alice", &[(10, 40)]);
        assert_eq!(replay.current("alice"), [on("alice", alice, 30, 40)]);
        assert_eq!(replay.current("bob"), [on("bob", bob, 30, 40)]);
    }
}

type Report = (u64, SessionId, WorkingSet);
fn edit(position: u64, name: &str, span: Option<Lines>) -> Report {
    let mut work = snapshot(&format!("edit-{position}"), &[]);
    if let Some(span) = span {
        work.files.insert("src/auth.ts".into(), Some(vec![span]));
    }
    work.validate().unwrap();
    (position, id(name), work)
}

fn apply(
    projection: &mut Coordinator,
    (position, actor, work): &Report,
) -> Vec<(SessionId, Signal)> {
    projection.apply(actor, *position, work.clone())
}

/// Freed on the path, a session is told to go on across all its lines.
fn resumed(position: u64, name: &str, span: Lines) -> (SessionId, Signal) {
    let (to, signal) = expected(position, name, Resume);
    (
        to,
        Signal {
            lines: Some(span),
            ..signal
        },
    )
}

fn expected(position: u64, name: &str, advice: Advice) -> (SessionId, Signal) {
    (
        id(name),
        Signal {
            position,
            report: ReportId(format!("edit-{position}")),
            advice,
            path: "src/auth.ts".into(),
            lines: Some(lines(30, 40)),
            other: None,
            branch: None,
            repeat: false,
            rebase: false,
            // Every branch here is pushed, so a yield says so.
            pushed: advice == Advice::Yield,
            waiting: false,
            build_on: None,
        },
    )
}

#[test]
fn shadow_replay_matches_live_line_thirty_deliveries_at_every_checkpoint() {
    for (first, second, first_span, second_span, withdrawn) in [
        ("alice", "bob", lines(10, 40), lines(30, 60), lines(10, 29)),
        ("bob", "alice", lines(30, 60), lines(10, 40), lines(41, 60)),
    ] {
        let reports = [
            edit(81, first, Some(first_span)),
            edit(82, second, Some(second_span)),
            edit(83, first, Some(withdrawn)),
            edit(84, first, Some(first_span)),
            edit(85, second, None),
        ];
        let mut live = Coordinator::default();
        let authority: Vec<_> = reports.iter().map(|r| apply(&mut live, r)).collect();
        // At 82 and 84 the visible edits match but the leader has changed.
        // Signals are emitted in recipient order, independent of arrival order.
        let (alice, bob) = if first == "alice" {
            (Continue, Yield)
        } else {
            (Yield, Continue)
        };
        assert_eq!(
            authority,
            [
                vec![],
                vec![expected(82, "alice", alice), expected(82, "bob", bob)],
                // Off the lines but in the file, the first keeps the second
                // waiting; back with newer lines, it lets the second go on.
                vec![],
                vec![expected(84, first, Yield), resumed(84, second, second_span)],
                vec![expected(85, first, Resume)],
            ]
        );

        // The checkpoint is a position in the retained report history. Restore
        // a fresh coordinator, discarding deliveries up to and including it.
        for checkpoint in 80..=85 {
            let prefix = reports.partition_point(|r| r.0 <= checkpoint);
            let history = serde_json::to_vec(&reports[..prefix]).unwrap();
            let restored: Vec<Report> = serde_json::from_slice(&history).unwrap();
            let mut shadow = Coordinator::default();
            for report in &restored {
                apply(&mut shadow, report);
            }
            if matches!(checkpoint, 82 | 84) {
                let owner = if checkpoint == 82 { first } else { second };
                assert_eq!(shadow.current(&id(owner))[0].advice, Continue);
            }
            let deliveries: Vec<_> = reports[prefix..]
                .iter()
                .map(|report| apply(&mut shadow, report))
                .collect();
            assert_eq!(
                deliveries,
                authority[prefix..],
                "{first} first, checkpoint {checkpoint}"
            );
        }
    }
}
