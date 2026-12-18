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

#[test]
fn yields_without_evidence_are_unknown_rather_than_successful() {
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
    let out = report(&[&timeline(1, Mode::SubstateOnly, &rows)]);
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
    expect(&out, "yields later cleared", "2 of 6 (33%)");
    expect(&out, "... then resumed the lines", "1 of 2 (50%)");
    expect(&out, "... resumption not seen", "1 of 2 (50%)");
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
        "offers that failed",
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
