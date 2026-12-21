use substate_client::output::wake;
use substate_protocol::{
    Advice, Batch, Lines, ReportId, SessionId, Signal,
    github::{Kind, Notice},
};

fn lines(start: u32, end: u32) -> Option<Lines> {
    Some(Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    })
}

fn notice(kind: Kind, wake: bool) -> Notice {
    Notice {
        position: 11,
        kind,
        wake,
        branch: "main".into(),
        head: "abcdef123456".into(),
        path: None,
        lines: None,
    }
}

fn signal(advice: Advice) -> Signal {
    Signal {
        position: 10,
        report: ReportId("private".into()),
        advice,
        path: "src/lib.rs".into(),
        lines: lines(3, 5),
        leader: None,
    }
}

#[test]
fn landing_replaces_only_the_corresponding_resume() {
    let resume = signal(Advice::Resume);
    let landed = Notice {
        path: Some(resume.path.clone()),
        lines: lines(2, 6),
        ..notice(Kind::Landed, true)
    };
    let mut batch = Batch {
        routes: vec![],
        keys: vec![],
        position: 15,
        notices: vec![landed],
        signals: vec![resume.clone()],
    };
    let (text, shown) = wake(batch.clone(), false).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("abcdef1 landed on main and changed src/lib.rs lines 2–6"));
    assert!(text.contains("Review"));
    assert!(shown.signals.is_empty());
    assert_eq!(shown.position, 15);
    // A broad clearance must not advise resuming on the changed lines.
    batch.signals[0].lines = lines(1, 4);
    batch.signals.extend([
        Signal {
            path: "other".into(),
            ..resume.clone()
        },
        Signal {
            lines: lines(7, 9),
            ..resume
        },
        signal(Advice::Yield),
    ]);
    let (text, shown) = wake(batch.clone(), false).unwrap();
    assert_eq!(text.matches("resume").count(), 2);
    assert_eq!(shown.signals, batch.signals[1..]);

    batch.notices[0].wake = false;
    let (text, shown) = wake(batch.clone(), false).unwrap();
    assert_eq!(shown.signals, batch.signals);
    assert!(text.lines().last().unwrap().contains("landed"));
}

#[test]
fn notes_never_wake_and_follow_both_kinds_of_actionable_advice() {
    let mut batch = Batch {
        routes: vec![],
        keys: vec![],
        position: 17,
        notices: vec![notice(Kind::Passed, false), notice(Kind::Green, false)],
        signals: vec![signal(Advice::Note)],
    };
    assert!(wake(batch.clone(), false).is_none());
    batch
        .notices
        .extend([notice(Kind::Failed, true), notice(Kind::Red, true)]);
    batch.signals.push(signal(Advice::Continue));
    let (text, _) = wake(batch, false).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 6);
    assert!(lines[0].contains("failed for abcdef1 on main"));
    assert!(lines[1].contains("fixer role"));
    assert!(lines[2].contains("Continue"));
    assert!(lines[3].contains("passed"));
    assert!(lines[4].contains("green again"));
    assert!(lines[5].contains("Carry on"));
}

#[test]
fn hostile_data_and_replay_stay_within_the_wake_budget() {
    let hostile = format!("\\\n\x1b\u{202e}\u{2028}\r{}", "界".repeat(300));
    let mut landed = Notice {
        path: Some(hostile.clone()),
        branch: hostile.clone(),
        head: hostile.clone(),
        lines: lines(u32::MAX, u32::MAX),
        ..notice(Kind::Landed, true)
    };
    let mut warning = signal(Advice::Yield);
    warning.path = hostile;
    warning.lines = landed.lines;
    let mut batch = Batch {
        routes: vec![],
        keys: vec![],
        notices: vec![landed.clone()],
        signals: (0..7)
            .map(|i| Signal {
                path: format!("{i}{}", warning.path),
                ..warning.clone()
            })
            .collect(),
        position: 50,
    };
    let (text, shown) = wake(batch.clone(), false).unwrap();
    assert_eq!(shown.signals.len(), 7);
    assert_eq!(text.lines().count(), 8);
    assert!(!text.contains("more."));
    assert!(text.lines().all(|l| {
        l.chars().count() <= 240
            && !l
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{202e}' | '\u{2028}'))
    }));
    landed.wake = false;
    batch.notices.push(landed);
    let (text, shown) = wake(batch, true).unwrap();
    assert_eq!(text.lines().count(), 8);
    assert!(text.starts_with("Replaying an unconfirmed wake.\n"));
    assert!(
        text.lines()
            .last()
            .unwrap()
            .starts_with("3 more. Use substate keys")
    );
    assert_eq!(shown.position, 50);
    assert_eq!(shown.signals.len(), 5);
    assert_eq!(shown.notices.len(), 1);
}

#[test]
fn reported_status_values_never_inherit_github_advice() {
    use substate_client::output::state;
    use substate_protocol::keys::{Record as Key, Source, Writer};
    let actor = SessionId("mine".into());
    let mut record = Key {
        value: None,
        key: "deploy/site".into(),
        resource_created: false,
        status: "red".into(),
        commit: None,
        holders: vec![],
        queue: vec![],
        slots: 0,
        term: 0,
        version: 1,
        position: 13,
        source: Source {
            kind: Writer::Webhook,
            id: "ci".into(),
            at: 100,
        },
        detail: None,
        link: None,
        paths: vec![],
    };
    let show = |r: &Key| state(std::slice::from_ref(r), &actor, true);
    assert_eq!(
        show(&record),
        "deploy/site  red  version=1  source=webhook/ci  at=100\n"
    );
    let id = "ABcd".repeat(10);
    record.commit = Some(id.clone());
    let text = show(&record);
    assert!(text.contains("red at ABcdABc") && text.contains(&format!("commit={id}\n")));
    assert!(!text.contains("GitHub") && !text.contains("fix") && !text.contains('\x1b'));
    let long_id = "F0".repeat(32);
    record.commit = Some(long_id.clone());
    assert!(show(&record).contains(&format!("commit={long_id}\n")));
    record.commit = Some("a\n\x1b\u{202e}🔑abcd".into());
    let text = show(&record);
    assert_eq!(text.lines().count(), 2);
    assert!(!text.contains(['\x1b', '\u{202e}']));
}

#[test]
fn one_instruction_per_file_keeps_exact_ranges_and_distinct_actions() {
    let signals = vec![
        signal(Advice::Yield),
        Signal {
            lines: lines(9, 12),
            ..signal(Advice::Yield)
        },
        signal(Advice::Yield),
        Signal {
            lines: lines(20, 21),
            ..signal(Advice::Continue)
        },
    ];
    let batch = Batch {
        routes: vec![],
        position: 11,
        keys: vec![],
        notices: vec![],
        signals,
    };
    let (text, shown) = wake(batch.clone(), true).unwrap();
    assert_eq!(text.lines().count(), 3);
    assert!(text.contains("src/lib.rs lines 3–5, 9–12."));
    assert!(text.contains("lines 20–21 first"));
    assert_eq!(shown, batch);
}

#[test]
fn yield_advice_names_the_session_that_goes_first() {
    let named = |name: &str, from| Signal {
        lines: lines(from, from + 1),
        leader: Some(name.into()),
        ..signal(Advice::Yield)
    };
    let batch = Batch {
        routes: vec![],
        position: 11,
        keys: vec![],
        notices: vec![],
        signals: vec![named("expiry", 3), named("login", 9), signal(Advice::Yield)],
    };
    let (text, _) = wake(batch, false).unwrap();
    // Yields to different sessions never merge into one line.
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.contains("expiry has precedence on src/lib.rs lines 3–4."));
    assert!(text.contains("login has precedence on src/lib.rs lines 9–10."));
    assert!(text.contains("Another session has precedence on src/lib.rs lines 3–5."));
}

#[test]
fn integration_note_only_rides_along_on_an_independent_wake() {
    use substate_protocol::routing::{Decision, Notice as Routed};
    let mut batch = Batch {
        position: 6,
        keys: vec![],
        signals: vec![],
        notices: vec![],
        routes: vec![Routed {
            position: 5,
            source: "sentry".into(),
            key: "alert/sentry/19/42".into(),
            reason: Decision::Touching,
        }],
    };
    assert!(wake(batch.clone(), false).is_none());
    batch.routes.push(Routed {
        position: 6,
        source: "sentry".into(),
        key: "alert/sentry/19/43".into(),
        reason: Decision::Yours,
    });
    let (text, display) = wake(batch, false).unwrap();
    assert!(text.contains("Touching"));
    assert!(text.contains("Yours"));
    assert!(text.contains("alert/sentry/19/43"));
    assert_eq!(display.routes[0].reason, Decision::Yours);
}

#[test]
fn repository_hints_preserve_facts_and_fall_back_instead_of_truncating() {
    use substate_client::output::{hints, wake_with};
    let batch = Batch {
        routes: vec![],
        keys: vec![],
        signals: vec![],
        position: 15,
        notices: vec![notice(Kind::Failed, true)],
    };
    let (text, shown) = wake_with(batch.clone(), true, &|event, values| {
        assert_eq!(event.id, "ci-failed");
        hints::expand("Inspect {{branch}} at {{commit}}.", values).ok()
    })
    .unwrap();
    assert!(text.starts_with("Replaying an unconfirmed wake.\nChecks failed for abcdef1 on main."));
    assert!(text.contains("Repository hint: Inspect main at abcdef123456."));
    assert_eq!(shown.position, 15);
    let fallback = wake_with(batch.clone(), false, &|_, _| Some("x".repeat(240))).unwrap();
    assert_eq!(fallback.0, wake(batch, false).unwrap().0);
}
