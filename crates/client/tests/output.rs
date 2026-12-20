use substate_client::output::{records, wake};
use substate_protocol::{
    Advice, Batch, Lines, ReportId, SessionId, Signal,
    github::{Kind, Notice, Record, Status},
};

#[test]
fn repository_state_bounds_untrusted_data_and_keeps_holder_ids_private() {
    let record = Record {
        key: format!("push/\n\x1b\u{202e}{}", "🥝".repeat(300)),
        head: "a".repeat(80),
        status: Status::Red,
        holder: Some(SessionId("private-id".into())),
        position: 99,
    };
    let text = records(&vec![record; 9], &SessionId("caller".into()));
    assert_eq!(text.lines().count(), 8);
    assert!(text.lines().all(|l| l.chars().count() <= 240));
    assert!(text.starts_with("push/���"));
    assert!(text.contains("Another session owns the fix"));
    assert!(!text.contains("private-id"));
    assert!(text.contains("2 more. Use substate state KEY"));
}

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
    assert!(lines[1].contains("substate take branch/main/health --session NAME"));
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
            .starts_with("3 more. Use substate state")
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
    let show = |r: &Key| state(std::slice::from_ref(r), &[], &actor);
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
fn lease_state_hides_identities_and_sanitises_metadata() {
    use substate_protocol::keys::{Record as Key, Source, Writer};
    let private = SessionId("opaque-private-session".into());
    let mine = SessionId("local-id".into());
    let key = Key {
        value: None,
        key: "lease/build".into(),
        resource_created: true,
        status: "held".into(),
        commit: None,
        holders: vec![private.clone()],
        queue: vec![private.clone(), mine.clone()],
        slots: 1,
        term: 42,
        version: 21,
        position: 23,
        source: Source {
            kind: Writer::Session,
            id: private.0.clone(),
            at: 100,
        },
        detail: Some("ready\n\x1b".into()),
        link: Some("https://example.test".into()),
        paths: vec!["x\ny".into()],
    };
    let state = substate_client::output::state(&[key], &[], &mine);
    for expected in [
        "version=21",
        "source=session",
        "holders=1/1",
        "queued=2",
        "term=42s",
        "#2 in line",
        "ready��",
        "x�y",
    ] {
        assert!(state.contains(expected), "{state}");
    }
    assert!(!state.contains(&private.0) && !state.contains(&mine.0));
}

#[test]
fn lease_wakes_retain_key_changes_and_other_advice() {
    use substate_protocol::keys::{Kind, Notice};
    let event = |kind| Notice {
        kind,
        key: "lease/build".into(),
        status: "ready".into(),
        position: 99,
    };
    let batch = Batch {
        routes: vec![],
        position: 100,
        keys: vec![
            event(Kind::Lost),
            event(Kind::Granted),
            event(Kind::Changed),
        ],
        notices: vec![notice(substate_protocol::github::Kind::Green, false)],
        signals: vec![signal(Advice::Yield)],
    };
    let (text, visible) = wake(batch, false).unwrap();
    assert!(text.contains("lost lease/build") && text.contains("hold lease/build"));
    assert!(text.contains("ready") && text.contains("precedence"));
    assert!(text.lines().last().unwrap().contains("green again"));
    assert_eq!(visible.keys.len(), 3);
    assert_eq!(visible.position, 100);
}

#[test]
fn public_preview_shows_all_eligible_paths_before_the_consent_ticket() {
    use substate_protocol::public::{PRECEDENCE_SECONDS, State, View};

    let mut view = View {
        state: State::Preview,
        fork: Some("example/fork".into()),
        upstream: Some("public/upstream".into()),
        identity: Some("contributor".into()),
        expires_in: 47,
        ticket: Some("test-ticket".into()),
        ..View::default()
    };
    for n in 0..10 {
        view.files.insert(format!("src/{n}.rs"), None);
    }
    let long_path = format!("{}tail.rs", "path/".repeat(101));
    view.files.insert(long_path.clone(), None);
    view.files.insert(
        "src/lib.rs".into(),
        Some(vec![lines(4, 5).unwrap(), lines(8, 9).unwrap()]),
    );
    let mut out = vec![];
    substate_client::output::public::describe(&mut out, &view).unwrap();
    let preview = String::from_utf8(out).unwrap();
    assert!(preview.starts_with(
        "public preview expires_in=47s\nfork=example/fork upstream=public/upstream\n"
    ));
    assert!(preview.contains("unpublished work"));
    assert!(preview.contains(&format!("{PRECEDENCE_SECONDS}s with a cooldown")));
    assert!(preview.contains("another contributor"));
    assert!(preview.contains("--identify label=\"contributor\""));
    assert_eq!(preview.matches("path only").count(), 11);
    assert!(preview.contains(&long_path));
    assert!(preview.contains("path=\"src/lib.rs\"  lines 4–5  lines 8–9"));
    assert!(preview.ends_with("\nticket=test-ticket\n"));
}

#[test]
fn workspace_groups_preserve_queue_order_and_identify_uncertain_slots() {
    use substate_protocol::groups::{Group, Job, State};
    let jobs = [
        State::Waiting,
        State::Uncertain,
        State::Running,
        State::Waiting,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, state)| Job {
        id: format!("{index:032x}"),
        state,
    })
    .collect();
    let group = Group {
        name: "org/123/build".into(),
        limit: 2,
        detail: Some("Mac\nbuilders\x1b".into()),
        jobs,
    };
    let text = substate_client::output::groups(&[group]);
    assert!(text.contains("org/123/build  limit=2  running=1  waiting=2  uncertain=1"));
    assert!(text.contains("Mac�builders�"));
    assert!(text.contains(&format!("{:032x}  uncertain (slot held)", 1)));
    assert!(text.contains(&format!("{:032x}  waiting #1", 0)));
    assert!(text.contains(&format!("{:032x}  waiting #2", 3)));
    assert!(substate_client::output::groups(&[]).contains("substate create-group"));
}

#[test]
fn public_matches_render_quoted_data_without_terminal_commands_or_ticket_replay() {
    use substate_protocol::public::{Order, Overlap, State, View};

    let overlap = Overlap {
        label: Some("name\n\x1b\u{202e}".into()),
        handle: "abc123".into(),
        order: Order::YouFirst,
        path: "path\"\nnext".into(),
        lines: lines(1, 2),
        expires_in: 12,
    };
    let mut view = View {
        state: State::Sharing,
        fork: Some("example/fork".into()),
        upstream: Some("public/upstream".into()),
        ticket: Some("old-ticket".into()),
        matches: vec![overlap],
        expires_in: 60,
        ..View::default()
    };
    let mut out = vec![];
    substate_client::output::public::describe(&mut out, &view).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains("old-ticket"));
    assert!(text.contains("identity=another contributor"));
    assert!(!text.contains(['\x1b', '\u{202e}']));
    assert!(text.contains("Public advisory handle=abc123  You go first."));
    assert!(text.ends_with("expires_in=12s  with=\"name���\"  path=\"path\\\"�next\" lines 1–2\n"));
    view.matches[0].handle = "bad\nhandle".into();
    assert!(substate_client::output::public::describe(&mut vec![], &view).is_err());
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
        reason: Decision::Asked,
    });
    let (text, display) = wake(batch, false).unwrap();
    assert!(text.contains("Touching"));
    assert!(text.contains("Asked"));
    assert!(text.contains("alert/sentry/19/43"));
    assert_eq!(display.routes[0].reason, Decision::Asked);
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
