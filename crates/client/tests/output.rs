use substate_client::output::{for_session, news, wake, wake_with};
use substate_protocol::{
    Advice, Batch, BuildOn, Lines, ReportId, SessionId, Signal, Told,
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
        branch: None,
        repeat: false,
        rebase: false,
        pushed: false,
        waiting: false,
        build_on: None,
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
    // Both remaining clearances, one line naming each place.
    assert_eq!(text.matches("resume").count(), 1, "{text}");
    assert!(
        text.contains("now on other lines 3–5; src/lib.rs lines 7–9."),
        "{text}"
    );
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
    let (text, display) = wake(batch.clone(), false).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].contains("abcdef1 landed on main"));
    // Going first rides along after what woke the session; a note, which
    // asks nothing, is taken as read without a line.
    assert!(lines[1].contains("green again"));
    assert!(lines[2].contains("fixer role"));
    assert!(lines[3].contains("Continue"), "{text}");
    assert!(!text.contains("Carry on"), "{text}");
    assert_eq!(display, batch);
    assert!(wake(told(17, vec![], &[signal(Advice::Continue)]), false).is_none());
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
    // Seven sessions, so seven lines: one session's places share a line.
    let signals: Vec<_> = (0..7)
        .map(|i| Signal {
            path: format!("{i}{}", warning.path),
            other: Some(format!("s{i}")),
            ..warning.clone()
        })
        .collect();
    let (text, display) = wake(told(50, vec![landed.clone()], &signals), false).unwrap();
    assert_eq!(shown(&display).len(), 7);
    assert_eq!(text.lines().count(), 8);
    assert!(!text.contains("more."));
    assert!(text.lines().all(|l| {
        l.chars().count() <= 400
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
    assert!(text.contains("is ahead of you in line on src/lib.rs lines 3–5, 9–12."));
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
    assert!(text.contains("expiry is ahead of you in line on src/lib.rs lines 3–4."));
    assert!(text.contains("login is ahead of you in line on src/lib.rs lines 9–10."));
    assert!(text.contains("Another session is ahead of you in line on src/lib.rs lines 3–5."));
    // One session's places in several files share one line and one instruction.
    let files = [
        named("expiry", 3),
        Signal {
            path: "src/api.rs".into(),
            ..named("expiry", 20)
        },
    ];
    let (text, _) = wake(told(11, vec![], &files), false).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.contains(
            "expiry is ahead of you in line on src/lib.rs lines 3–4; src/api.rs lines 20–21."
        ),
        "{text}"
    );
    assert_eq!(text.matches("push now to go first").count(), 1, "{text}");
}

#[test]
fn a_review_and_a_failed_check_say_where_to_look() {
    let say = |key: &str, status: &str, detail: Option<&str>| {
        let notice = keys::Notice {
            position: 5,
            key: key.into(),
            status: status.into(),
            kind: keys::Kind::Changed,
            commit: Some("a".repeat(40)),
            told: vec![],
            messages: vec![],
            deploy: None,
            standing: false,
            no_deploy: false,
            detail: detail.map(Into::into),
            link: Some("https://github.com/o/r/pull/12".into()),
        };
        let batch = Batch {
            failures: vec![],
            position: 5,
            keys: vec![notice],
        };
        let (text, _) = wake(batch, false).unwrap();
        text.lines().next().unwrap().to_owned()
    };
    let text = say(
        "substate/reviews/topic/login/casey",
        "changes requested",
        None,
    );
    let want = "casey requested changes to topic/login. Read the review and address it. \
        https://github.com/o/r/pull/12";
    assert!(text.contains(want), "{text}");
    let text = say(
        "substate/reviews/topic/login/casey/comments",
        "commented",
        None,
    );
    assert!(text.contains("casey commented on topic/login."), "{text}");
    let text = say("substate/merge-queue/topic", "left", Some("ci failure"));
    let want = "topic fell out of the merge queue. GitHub's reason: ci failure.";
    assert!(text.contains(want), "{text}");
    let text = say("substate/health/topic", "red", Some("src/app.rs line 42"));
    assert!(
        text.contains("on topic, first at src/app.rs line 42."),
        "{text}"
    );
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
        messages: vec![],
        deploy: None,
        standing: false,
        no_deploy: false,
        detail: None,
        link: None,
    };
    let mut batch = Batch {
        failures: vec![],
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
    // What a key held when the watch began is no change.
    batch.keys[1].standing = true;
    let (text, _) = wake(batch.clone(), false).unwrap();
    assert!(text.contains("test/login is ready."), "{text}");
    // Work of its own that landed says so when no deploy will follow.
    assert!(!text.contains("watch no deploy"), "{text}");
    batch.keys[1].no_deploy = true;
    let (text, _) = wake(batch, false).unwrap();
    let line = text.lines().find(|l| l.starts_with("test/login")).unwrap();
    assert!(
        line.contains("You watch no deploy, so none will wake you"),
        "{line}"
    );
}

#[test]
fn a_branch_health_wake_says_what_its_checks_did() {
    let health = |status: &str| Batch {
        failures: vec![],
        position: 9,
        keys: vec![keys::Notice {
            position: 9,
            key: "substate/health/login".into(),
            status: status.into(),
            kind: keys::Kind::Changed,
            commit: Some("abcdef123456".into()),
            told: vec![],
            messages: vec![],
            deploy: None,
            standing: false,
            no_deploy: false,
            detail: None,
            link: None,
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
        failures: vec![],
        position: 15,
        keys: vec![keys::Notice {
            position: 15,
            key: "substate/health/main".into(),
            status: "red".into(),
            kind: keys::Kind::Changed,
            commit: Some("abcdef123456".into()),
            told: vec![],
            messages: vec![],
            deploy: None,
            standing: false,
            no_deploy: false,
            detail: None,
            link: None,
        }],
    };
    let (text, shown) = wake_with(batch.clone(), true, false, &|event, values| {
        assert_eq!(event.id, "ci-failed");
        hints::expand("Inspect {{branch}} at {{commit}}.", values).ok()
    })
    .unwrap();
    assert!(text.starts_with("Replaying an unconfirmed wake.\nChecks failed for abcdef1 on main."));
    assert!(text.contains("Repository hint: Inspect main at abcdef123456."));
    assert_eq!(shown.position, 15);
    let fallback = wake_with(batch.clone(), false, false, &|_, _| Some("x".repeat(400))).unwrap();
    assert_eq!(fallback.0, wake(batch, false).unwrap().0);
}

#[test]
fn advice_names_the_branch_before_the_session_and_repeats_stay_quiet() {
    let leader = Signal {
        other: Some("auto-31c3".into()),
        branch: Some("bob/pinned".into()),
        lines: lines(7, 7),
        ..signal(Advice::Yield)
    };
    let (text, _) = wake(told(11, vec![], std::slice::from_ref(&leader)), false).unwrap();
    assert!(
        text.contains(
            "bob/pinned (session auto-31c3) is ahead of you in line on src/lib.rs line 7."
        ),
        "{text}"
    );
    // A full session id and branch leave the instruction whole.
    let long = Signal {
        other: Some(format!("auto-{}", "0123456789".repeat(4))),
        branch: Some("bob/comment-likes-and-more".into()),
        ..leader.clone()
    };
    let (text, _) = wake(told(11, vec![], &[long]), false).unwrap();
    assert!(text.contains("and can build on it."), "{text}");
    let branch_only = Signal {
        other: None,
        ..leader.clone()
    };
    let (text, _) = wake(told(11, vec![], &[branch_only]), false).unwrap();
    assert!(text.contains("bob/pinned is ahead of you"), "{text}");
    // A branch built on the leader's, which has changed since, rebases.
    let rebase = Signal {
        rebase: true,
        ..leader.clone()
    };
    let (text, _) = wake(told(11, vec![], &[rebase]), false).unwrap();
    assert!(
        text.contains("bob/pinned (session auto-31c3) changed since you built on it"),
        "{text}"
    );
    assert!(
        text.contains("Rebase onto its branch as it is now"),
        "{text}"
    );
    // Only a repeat: nothing wakes, so it waits for the next wake.
    let repeat = Signal {
        repeat: true,
        ..leader
    };
    assert!(wake(told(11, vec![], &[repeat]), false).is_none());
}

#[test]
fn a_yield_to_an_unpushed_branch_says_finished_work_can_go_first() {
    let (text, _) = wake(told(11, vec![], &[signal(Advice::Yield)]), false).unwrap();
    assert!(text.contains("isn't pushed. If yours is tested and no pushed branch is ahead of you, push now to go first."), "{text}");
    assert!(!text.contains("only after it lands"), "{text}");
}

#[test]
fn a_yield_to_a_pushed_branch_says_to_build_on_it() {
    let pushed = Signal {
        other: Some("auto-31c3".into()),
        branch: Some("bob/pinned".into()),
        pushed: true,
        ..signal(Advice::Yield)
    };
    let (text, _) = wake(told(11, vec![], &[pushed]), false).unwrap();
    assert!(text.contains("bob/pinned (session auto-31c3) is ahead of you in line on src/lib.rs lines 3–5, and its branch is pushed. If your CI can land a branch on top of another, build on it now"), "{text}");
}

#[test]
fn advice_for_a_session_already_waiting_rides_along_with_its_next_wake() {
    let more = Signal {
        other: Some("auto-77aa".into()),
        branch: Some("carol/series".into()),
        waiting: true,
        ..signal(Advice::Yield)
    };
    let freed = Signal {
        path: "src/main.rs".into(),
        waiting: true,
        ..signal(Advice::Resume)
    };
    let held = [more.clone(), freed.clone()];
    assert!(wake(told(11, vec![], &held), false).is_none());
    // Read before a push, they show.
    let (read, _) = wake_with(told(11, vec![], &held), false, true, &|_, _| None).unwrap();
    assert!(
        read.contains("carol/series (session auto-77aa) is ahead"),
        "{read}"
    );
    // The wake that frees it last shows them too.
    let last = Signal {
        path: "src/web.rs".into(),
        position: 12,
        ..signal(Advice::Resume)
    };
    let (text, _) = wake(told(12, vec![], &[more, freed, last]), false).unwrap();
    assert!(
        text.contains("carol/series (session auto-77aa) is ahead"),
        "{text}"
    );
    assert!(
        text.contains("src/main.rs") && text.contains("src/web.rs"),
        "{text}"
    );
}

#[test]
fn of_several_pushed_branches_a_yield_says_which_to_build_on() {
    let pushed = |build_on| Signal {
        other: Some("auto-31c3".into()),
        branch: Some("bob/pinned".into()),
        pushed: true,
        build_on: Some(build_on),
        ..signal(Advice::Yield)
    };
    let text = |build_on| {
        wake(told(11, vec![], &[pushed(build_on)]), false)
            .unwrap()
            .0
    };
    let this = text(BuildOn::This);
    assert!(this.contains("is pushed and holds the other pushed branches ahead of you. If your CI can land a branch on top of another, build on it now"), "{this}");
    let other = text(BuildOn::Other("carol/series".into()));
    assert!(other.contains("but carol/series, pushed too, holds it. If your CI can land a branch on top of another, build on carol/series now"), "{other}");
    assert!(
        other.contains("Otherwise push yours only after carol/series lands."),
        "{other}"
    );
    let neither = text(BuildOn::Neither);
    assert!(neither.contains("none holds all the rest. Push yours only after all but one of them land, then build on that one."), "{neither}");
}

#[test]
fn a_repeat_on_another_wake_is_taken_as_read_unsaid() {
    let repeat = Signal {
        other: Some("auto-31c3".into()),
        branch: Some("bob/pinned".into()),
        repeat: true,
        ..signal(Advice::Yield)
    };
    let new = Signal {
        other: Some("auto-77aa".into()),
        branch: Some("carol/series".into()),
        repeat: false,
        ..repeat.clone()
    };
    let batch = told(11, vec![], &[repeat, new]);
    let (text, display) = wake(batch.clone(), false).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.contains("carol/series (session auto-77aa) is ahead"),
        "{text}"
    );
    assert_eq!(display, batch);
}

#[test]
fn one_listener_prints_a_message_to_two_of_its_sessions_once() {
    let mut printed = vec![];
    let told = "carol (session c) tells you: limits are 10 a day\n";
    let ahead = "carol/series (session c) is ahead of you\n";
    let mut say = |to: &str, text: &str| news(&for_session(Some(to), to, text), &mut printed);
    assert!(say("alice/a", told));
    assert!(!say("alice/b", told));
    // Advice is each session's own to act on, even when it reads the same.
    assert!(say("alice/a", ahead));
    assert!(say("alice/b", ahead));
}

#[test]
fn a_message_from_another_session_is_shown_as_said() {
    let batch = Batch {
        failures: vec![],
        position: 7,
        keys: vec![keys::Notice {
            position: 7,
            key: "substate/sessions/bob/messages".into(),
            status: "message".into(),
            kind: keys::Kind::Changed,
            commit: None,
            told: vec![],
            messages: vec![keys::Message {
                position: 7,
                from: "carol".into(),
                branch: Some("carol/reactions".into()),
                text: "I push the Reaction type first; build on it".into(),
            }],
            deploy: None,
            standing: false,
            no_deploy: false,
            detail: None,
            link: None,
        }],
    };
    let (text, display) = wake(batch.clone(), false).unwrap();
    assert!(
        text.contains(
            "carol/reactions (session carol) tells you: I push the Reaction type first; build on it"
        ),
        "{text}"
    );
    assert_eq!(display, batch);
}
