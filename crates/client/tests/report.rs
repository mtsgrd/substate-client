//! The report is only as good as its denominators and its unknowns.
use substate_client::report::Report;
use substate_protocol::diagnostics::{BUCKETS, Counter, Diagnostic, Event, Mode, Timing, Totals};

const H: u64 = Diagnostic::HANDLES;

/// Rows of one run as (elapsed, session, position, correlation, event).
fn timeline(started: u64, mode: Mode, rows: &[(u64, u64, u64, u64, Event)]) -> String {
    rows.iter()
        .map(|&(elapsed_ms, session, position, correlation, event)| {
            let mut row = serde_json::to_value(Diagnostic {
                mode,
                elapsed_ms,
                session,
                correlation,
                position,
                event,
            })
            .unwrap();
            row["started_ms"] = started.into();
            format!("{row}\n")
        })
        .collect()
}

fn report(texts: &[&str]) -> String {
    let mut report = Report::default();
    for text in texts {
        report.add(text);
    }
    report.to_string()
}

#[track_caller]
fn expect(report: &str, label: &str, value: &str) {
    let found: Vec<_> = report
        .lines()
        .filter_map(|line| line.trim().strip_prefix(label))
        .map(str::trim)
        .collect();
    assert_eq!(found, [value], "{label}\n{report}");
}

#[test]
fn first_report_persists_across_segment_rotation_without_counting_a_return_twice() {
    use Event::*;
    let before = timeline(
        1,
        Mode::Hosted,
        &[
            (0, 0, 0, H, DaemonStart),
            (5, 1, 0, 0, Start),
            (6, 1, 0, 0, WatchStart),
            (8, 2, 0, 0, Start),
            (9, 2, 0, 0, End),
        ],
    );
    let after = timeline(
        1,
        Mode::Hosted,
        &[
            (105, 1, 1, 1, Rescan),
            (110, 1, 0, 0, Away),
            (111, 1, 0, 0, WatchStop),
            (120, 1, 0, 0, Start),
            (125, 1, 0, 0, WatchStart),
            (140, 1, 2, 2, Changed),
        ],
    );
    let out = report(&[&before, &after]);
    expect(&out, "first starts with a report accepted", "1 of 2 (50%)");
    expect(
        &out,
        "time: start to first accepted report",
        "n=1 p50 0.100s p90 0.100s max 0.100s, no end seen 1",
    );
    expect(&out, "sessions watched at last client event", "1");
    expect(
        &report(&[&after]),
        "sessions watched at last client event",
        "not recorded",
    );
}

#[test]
fn the_last_run_does_not_inherit_active_watches_or_complete_an_older_start() {
    use Event::*;
    let first = timeline(
        1,
        Mode::Hosted,
        &[
            (0, 0, 0, H, DaemonStart),
            (1, 1, 0, 0, Start),
            (2, 1, 0, 0, WatchStart),
        ],
    );
    let second = timeline(
        2,
        Mode::Hosted,
        &[
            (0, 0, 0, H, DaemonStart),
            (1, 1, 0, 0, WatchStart),
            (2, 1, 1, 1, Rescan),
            (3, 1, 0, 0, Away),
            (4, 2, 0, 0, WatchStart),
            (5, 2, 0, 0, End),
        ],
    );
    let out = report(&[&first, &second]);
    expect(&out, "first starts with a report accepted", "0 of 1 (0%)");
    expect(&out, "sessions watched at last client event", "0");
}

#[test]
fn failed_attempts_share_a_batch_and_only_its_own_cursor_can_cover_it() {
    use Event::*;
    let first = timeline(
        1,
        Mode::Hosted,
        &[
            (0, 0, 0, H, DaemonStart),
            (1, 1, 2, 2, QueueFailed),
            (2, 1, 2, 2, QueueFailed),
            (3, 1, 2, 2, OutputFailed),
            (4, 2, 2, 2, QueueFailed),
            (5, 1, 3, 3, Acknowledged),
            (6, 1, 4, 4, OutputFailed),
        ],
    );
    let second = timeline(
        2,
        Mode::Hosted,
        &[
            (0, 0, 0, H, DaemonStart),
            (1, 1, 5, 5, Acknowledged),
            (2, 1, 5, 5, QueueFailed),
        ],
    );
    let out = report(&[&first, &second]);
    expect(&out, "... failed to queue", "4");
    expect(&out, "offers that failed", "2");
    expect(&out, "batches with queue or output failures", "4");
    expect(&out, "... covered by confirmed output", "2 of 4 (50%)");
    expect(&out, "... still unconfirmed", "2 of 4 (50%)");
}

#[test]
fn delivery_keeps_folded_failed_and_unfinished_work_apart() {
    use Event::*;
    let text = timeline(
        1,
        Mode::SubstateOnly,
        &[
            (0, 0, 0, H, DaemonStart),
            (100, 1, 1, 1, Changed),
            (300, 2, 1, 1, Expected),
            (350, 2, 1, 1, Queued),
            (400, 2, 1, 1, Received),
            (500, 2, 1, 1, OutputFailed),
            (900, 1, 2, 2, Changed),
            (1000, 2, 2, 2, Expected),
            (1100, 2, 2, 2, Replay),
            (1300, 2, 2, 2, ReadDirect),
            (1300, 2, 2, 2, Acknowledged),
            (2000, 3, 3, 3, Expected),
        ],
    );
    let out = report(&[&text]);
    expect(&out, "batches first seen by the client", "3");
    expect(&out, "... with no local change at that position", "1");
    expect(&out, "printed at that position", "1 of 3 (33%)");
    expect(&out, "... or folded into a later batch", "1");
    expect(&out, "never confirmed printed", "1 of 3 (33%)");
    expect(&out, "output confirmed per offer", "1 of 2 (50%)");
    expect(&out, "offers that failed", "1");
    expect(
        &out,
        "time: change to first seen",
        "n=2 p50 0.100s p90 0.200s max 0.200s, no end seen 0",
    );
    expect(
        &out,
        "time: first seen to printed",
        "n=2 p50 0.300s p90 1.000s max 1.000s, no end seen 1",
    );
    expect(&out, "all service counters", "not recorded");
}

fn mixed_yield_report() -> String {
    use Event::*;
    let mut rows = vec![(0, 0, 0, H, DaemonStart)];
    let outcomes: [&[Event]; 6] = [
        &[],
        &[YieldCleared],
        &[Moved, YieldCleared, Resumed],
        &[Moved, EditedAgain],
        &[Superseded],
        &[Unknown],
    ];
    for (handle, after) in (H + 1..).zip(outcomes) {
        rows.push((10, 1, 5, handle, Yield));
        rows.extend(after.iter().map(|&event| (20, 1, 5, handle, event)));
    }
    report(&[&timeline(1, Mode::SubstateOnly, &rows)])
}

#[test]
fn yields_without_evidence_are_unknown_rather_than_successful() {
    let out = mixed_yield_report();
    expect(&out, "what followed each yield", "6");
    expect(&out, "... worked elsewhere, left the lines", "1 of 6 (17%)");
    expect(
        &out,
        "... worked elsewhere, then edited them",
        "1 of 6 (17%)",
    );
    expect(&out, "... edited the lines again at once", "0 of 6 (0%)");
    expect(&out, "... unknown: evidence lost", "1 of 6 (17%)");
    expect(
        &out,
        "... unknown: replaced by later advice",
        "1 of 6 (17%)",
    );
    expect(&out, "... unknown: nothing observed", "2 of 6 (33%)");
}

#[test]
fn resumption_counts_only_yields_that_cleared() {
    let out = mixed_yield_report();
    expect(&out, "yields later cleared", "2 of 6 (33%)");
    expect(
        &out,
        "moved, cleared, then resumed per yield",
        "1 of 6 (17%)",
    );
    expect(&out, "... then resumed the lines", "1 of 2 (50%)");
    expect(&out, "... resumption not seen", "1 of 2 (50%)");
}

#[test]
fn a_move_after_clearance_or_an_early_return_cannot_count_as_a_completed_handoff() {
    use Event::*;
    let rows = timeline(
        1,
        Mode::Hosted,
        &[
            (0, 1, 1, H + 1, Yield),
            (1, 1, 1, H + 1, YieldCleared),
            (2, 1, 1, H + 1, Moved),
            (3, 1, 2, H + 2, Yield),
            (4, 1, 2, H + 2, Moved),
            (5, 1, 2, H + 2, EditedAgain),
            (6, 1, 2, H + 2, YieldCleared),
            (7, 1, 2, H + 2, Resumed),
            (8, 1, 3, H + 3, Yield),
            (9, 1, 3, H + 3, YieldCleared),
            (10, 1, 3, H + 3, Resumed),
            (11, 1, 4, H + 4, Yield),
            (12, 1, 4, H + 4, Moved),
            (13, 1, 4, H + 4, Unknown),
            (14, 1, 4, H + 4, YieldCleared),
            (15, 1, 4, H + 4, Resumed),
        ],
    );
    let out = report(&[&rows]);
    expect(&out, "... unknown: nothing observed", "2 of 4 (50%)");
    expect(&out, "... unknown: evidence lost", "1 of 4 (25%)");
    expect(&out, "... worked elsewhere, left the lines", "0 of 4 (0%)");
    expect(&out, "... then resumed the lines", "3 of 4 (75%)");
    expect(
        &out,
        "moved, cleared, then resumed per yield",
        "0 of 4 (0%)",
    );
}

#[test]
fn a_timeline_without_handles_admits_what_it_cannot_tell() {
    use Event::*;
    let out = report(&[&timeline(
        1,
        Mode::SubstateOnly,
        &[
            (1, 1, 5, 5, Yield),
            (1, 1, 5, 5, Precedence),
            (2, 1, 5, 5, Moved),
            (3, 1, 6, 6, Yield),
            (4, 1, 6, 6, Moved),
        ],
    )]);
    expect(&out, "... worked elsewhere, left the lines", "1 of 2 (50%)");
    expect(&out, "... unknown: mixed with other advice", "1 of 2 (50%)");
    for label in [
        "yields later cleared",
        "moved, cleared, then resumed per yield",
        "offers that failed",
        "batches with queue or output failures",
        "lease requests",
    ] {
        expect(&out, label, "not recorded");
    }
}

#[test]
fn leases_and_connections_pair_only_within_one_session_and_run() {
    use Event::*;
    let first = timeline(
        1,
        Mode::SubstateOnly,
        &[
            (0, 1, 0, H + 1, LeaseQueued),
            (5, 2, 0, H + 2, LeaseQueued),
            (10, 2, 0, H + 2, LeaseGranted),
            (20, 1, 0, 0, Disconnected),
        ],
    );
    let second = timeline(
        2,
        Mode::SubstateOnly,
        &[
            (0, 0, 0, H, DaemonStart),
            (30, 1, 0, H + 1, LeaseGranted),
            (40, 1, 0, 0, Reconnected),
        ],
    );
    let out = report(&[&first, &second]);
    expect(
        &out,
        "time: queued to granted",
        "n=1 p50 0.005s p90 0.005s max 0.005s, no end seen 1",
    );
    expect(
        &out,
        "time: disconnected to reconnected",
        "n=0, no end seen 1",
    );
}

#[test]
fn service_presence_uses_only_the_latest_snapshot_and_honours_missing_counters() {
    let snapshot = |started_ms, counters| {
        serde_json::to_string(&Totals {
            mode: Mode::Hosted,
            started_ms,
            elapsed_ms: 20,
            counters,
            timings: Default::default(),
        })
        .unwrap()
    };
    let legacy = snapshot(1, [(Counter::PairGranted, 2)].into());
    let old = snapshot(
        2,
        [
            (Counter::ConnectedSessions, 4),
            (Counter::PairedSessionConnected, 3),
        ]
        .into(),
    );
    let new = snapshot(
        3,
        [
            (Counter::ConnectedSessions, 0),
            (Counter::PairedSessionConnected, 1),
        ]
        .into(),
    );
    let latest = "connected sessions at latest snapshot";
    let paired = "paired sessions first connected";
    let out = report(&[&new, &old]);
    expect(&out, latest, "0");
    expect(&out, paired, "4");
    let out = report(&[&legacy]);
    expect(&out, latest, "not recorded");
    expect(&out, paired, "not recorded");
    let out = report(&[&legacy, &old, &new]);
    expect(&out, latest, "0");
    expect(&out, paired, "4 (2 of 3 runs recorded)");
}

#[test]
fn synthetic_runs_stay_separate_and_unreadable_rows_are_counted() {
    let mut totals = Totals {
        mode: Mode::Fixture,
        started_ms: 1,
        elapsed_ms: 2,
        counters: Counter::ALL.iter().map(|&c| (c, 0)).collect(),
        timings: Timing::ALL
            .iter()
            .map(|&t| (t, vec![0; BUCKETS.len() + 1]))
            .collect(),
    };
    totals.counters.insert(Counter::SharedHistory, 3);
    totals.counters.insert(Counter::IndependentCommits, 1);
    totals.timings.insert(Timing::Request, {
        let mut slots = vec![0; BUCKETS.len() + 1];
        (slots[3], slots[BUCKETS.len()]) = (9, 1);
        slots
    });
    let totals = serde_json::to_string(&totals).unwrap();
    let real = timeline(1, Mode::SubstateOnly, &[(0, 1, 1, 1, Event::Changed)]);
    let smoke = timeline(2, Mode::HostedSmoke, &[(0, 1, 1, 1, Event::Changed)]);
    let future = r#"{"mode":"substate_only","event":"invented"}"#;
    let out = report(&[&real, &smoke, &totals, future]);
    let sections: Vec<_> = out.split("\n\n").filter(|s| s.contains("rows")).collect();
    assert_eq!(sections.len(), 3, "{out}");
    let checks = &out[out.find("Fixtures and automated checks").unwrap()..];
    expect(checks, "... suppressed: one shared commit", "3 of 4 (75%)");
    expect(
        checks,
        "handling: session request",
        "n=10 p50 <=10ms p90 <=10ms max >5000ms",
    );
    assert!(!out[..out.find("Fixtures").unwrap()].contains("shared commit"));
    assert!(out.contains("1 lines could not be read"));
}
