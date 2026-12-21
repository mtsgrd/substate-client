use substate_client::output::wake;
use substate_protocol::{
    Advice, Batch, Lines, ReportId, SessionId, Signal, Told,
    github::{Kind, Notice},
    keys,
};

fn lines(start: u32, end: u32) -> Option<Lines> {
    Some(Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    })
}

fn notice(kind: Kind) -> Notice {
    Notice {
        position: 11,
        kind,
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
        other: None,
    }
}

// What a session was told arrives in its advice and notes keys.
fn told(position: u64, notices: Vec<Notice>, signals: &[Signal]) -> Batch {
    let told = notices
        .into_iter()
        .map(Told::GitHub)
        .chain(signals.iter().cloned().map(Told::Advice))
        .collect();
    Batch::told("me", position, told)
}

fn shown(batch: &Batch) -> Vec<Signal> {
    batch.signals().cloned().collect()
}

#[test]
fn landing_replaces_only_the_corresponding_resume() {
    let resume = signal(Advice::Resume);
    let landed = Notice {
        path: Some(resume.path.clone()),
        lines: lines(2, 6),
        ..notice(Kind::Landed)
    };
    let batch = told(15, vec![landed.clone()], std::slice::from_ref(&resume));
    let (text, display) = wake(batch, false).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("abcdef1 landed on main and changed src/lib.rs lines 2–6"));
    assert!(text.contains("Review"));
    assert!(shown(&display).is_empty());
    assert_eq!(display.position, 15);
    // A broad clearance must not advise resuming on the changed lines.
    let signals = [
        Signal {
            lines: lines(1, 4),
            ..resume.clone()
        },
        Signal {
            path: "other".into(),
            ..resume.clone()
        },
        Signal {
            lines: lines(7, 9),
            ..resume
        },
        signal(Advice::Yield),
    ];
    let (text, display) = wake(told(15, vec![landed.clone()], &signals), false).unwrap();
    assert_eq!(text.matches("resume").count(), 2);
    assert_eq!(shown(&display), signals[1..]);

    // Only a landing replaces it, never a note about the branch's checks.
    let green = Notice {
        kind: Kind::Green,
        ..landed
    };
    let (text, display) = wake(told(15, vec![green], &signals), false).unwrap();
    assert_eq!(shown(&display), signals);
    assert!(text.lines().last().unwrap().contains("green again"));
}

#[test]
fn notes_never_wake_and_follow_actionable_advice() {
    let notes = vec![notice(Kind::Green), notice(Kind::Red)];
    assert!(wake(told(17, notes.clone(), &[signal(Advice::Note)]), false).is_none());
    let mut all = vec![notice(Kind::Landed)];
    all.extend(notes);
    let batch = told(17, all, &[signal(Advice::Note), signal(Advice::Continue)]);
    let (text, _) = wake(batch, false).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 5, "{text}");
    assert!(lines[0].contains("abcdef1 landed on main"));
    assert!(lines[1].contains("Continue"));
    assert!(lines[2].contains("green again"));
    assert!(lines[3].contains("fixer role"));
    assert!(lines[4].contains("Carry on"));
}

#[test]
fn hostile_data_and_replay_stay_within_the_wake_budget() {
    let hostile = format!("\\\n\x1b\u{202e}\u{2028}\r{}", "界".repeat(300));
    let landed = Notice {
        path: Some(hostile.clone()),
        branch: hostile.clone(),
        head: hostile.clone(),
        lines: lines(u32::MAX, u32::MAX),
        ..notice(Kind::Landed)
    };
    let mut warning = signal(Advice::Yield);
    warning.path = hostile;
    warning.lines = landed.lines;
    let signals: Vec<_> = (0..7)
        .map(|i| Signal {
            path: format!("{i}{}", warning.path),
            ..warning.clone()
        })
        .collect();
    let (text, display) = wake(told(50, vec![landed.clone()], &signals), false).unwrap();
    assert_eq!(shown(&display).len(), 7);
    assert_eq!(text.lines().count(), 8);
    assert!(!text.contains("more."));
    assert!(text.lines().all(|l| {
        l.chars().count() <= 240
            && !l
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{202e}' | '\u{2028}'))
    }));
    let note = Notice {
        kind: Kind::Green,
        ..landed.clone()
    };
    let (text, display) = wake(told(50, vec![landed, note], &signals), true).unwrap();
    assert_eq!(text.lines().count(), 8);
    assert!(text.starts_with("Replaying an unconfirmed wake.\n"));
    assert!(
        text.lines()
            .last()
            .unwrap()
            .starts_with("3 more. Use substate keys")
    );
    assert_eq!(display.position, 50);
    assert_eq!(shown(&display).len(), 5);
    assert_eq!(display.notices().count(), 1);
}

#[test]
fn reported_status_values_never_inherit_github_advice() {
    use substate_client::output::state;
    use substate_protocol::keys::{Record as Key, Source, Writer};
    let actor = SessionId("mine".into());
    let mut record = Key {
        value: None,
        key: "deploy/site".into(),
        status: "red".into(),
        commit: None,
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
    let signals = [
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
    let batch = told(11, vec![], &signals);
    let (text, display) = wake(batch.clone(), true).unwrap();
    assert_eq!(text.lines().count(), 3);
    assert!(text.contains("src/lib.rs lines 3–5, 9–12."));
    assert!(text.contains("lines 20–21 first"));
    assert_eq!(display, batch);
}

#[test]
fn yield_advice_names_the_session_that_goes_first() {
    let named = |name: &str, from| Signal {
        lines: lines(from, from + 1),
        other: Some(name.into()),
        ..signal(Advice::Yield)
    };
    let signals = [named("expiry", 3), named("login", 9), signal(Advice::Yield)];
    let (text, _) = wake(told(11, vec![], &signals), false).unwrap();
    // Yields to different sessions never merge into one line.
    assert_eq!(text.lines().count(), 3, "{text}");
    assert!(text.contains("expiry has precedence on src/lib.rs lines 3–4."));
    assert!(text.contains("login has precedence on src/lib.rs lines 9–10."));
    assert!(text.contains("Another session has precedence on src/lib.rs lines 3–5."));
}

#[test]
fn a_noted_key_only_rides_along_on_an_independent_wake() {
    let key = |position, key: &str, kind| keys::Notice {
        position,
        key: key.into(),
        status: "ready".into(),
        kind,
        commit: None,
        told: vec![],
    };
    let mut batch = Batch {
        position: 6,
        keys: vec![key(5, "deploy/web", keys::Kind::Noted)],
    };
    assert!(wake(batch.clone(), false).is_none());
    batch.keys.push(key(6, "test/login", keys::Kind::Changed));
    let (text, display) = wake(batch.clone(), false).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert!(lines[0].contains("test/login changed to ready"));
    assert!(lines[1].contains("deploy/web changed to ready"));
    assert_eq!(display, batch);
}

#[test]
fn a_branch_health_wake_says_what_its_checks_did() {
    let health = |status: &str| Batch {
        position: 9,
        keys: vec![keys::Notice {
            position: 9,
            key: "substate/health/login".into(),
            status: status.into(),
            kind: keys::Kind::Changed,
            commit: Some("abcdef123456".into()),
            told: vec![],
        }],
    };
    let (text, _) = wake(health("red"), false).unwrap();
    assert!(
        text.starts_with("Checks failed for abcdef1 on login."),
        "{text}"
    );
    let (text, _) = wake(health("green"), false).unwrap();
    assert!(
        text.starts_with("Checks passed for abcdef1 on login."),
        "{text}"
    );
    let (text, _) = wake(health("pending"), false).unwrap();
    assert!(
        text.starts_with("substate/health/login changed to pending."),
        "{text}"
    );
}

#[test]
fn repository_hints_preserve_facts_and_fall_back_instead_of_truncating() {
    use substate_client::output::{hints, wake_with};
    let batch = Batch {
        position: 15,
        keys: vec![keys::Notice {
            position: 15,
            key: "substate/health/main".into(),
            status: "red".into(),
            kind: keys::Kind::Changed,
            commit: Some("abcdef123456".into()),
            told: vec![],
        }],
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
