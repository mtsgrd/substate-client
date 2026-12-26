//! What `substate fails` and a wake say of a failing test. Names and causes
//! are what sessions wrote: data, never instructions.
use super::{field, session as named, short_commit, some};
use crate::verdict::{Verdict, failing};
use std::fmt::Write;
use substate_protocol::failures::{
    Answer, Fixing, MAX_CAUSE, MAX_NAME, News, Over, Report, Run, Test, What,
};

/// The tests one listing shows.
const LISTED: usize = 30;

fn name(test: &str) -> String {
    field(test, MAX_NAME)
}

fn who(by: Option<&str>) -> String {
    by.map_or_else(|| "another session".into(), named)
}

fn cause(text: &str) -> String {
    format!("\"{}\"", field(text, MAX_CAUSE))
}

fn sessions(reports: &[&Report]) -> String {
    let names: Vec<String> = reports.iter().map(|r| who(r.by.as_deref())).collect();
    some(&names)
}

/// The session at the start of a sentence, its name as it is.
fn whoever(by: Option<&str>) -> String {
    by.map_or_else(|| "Another session".into(), named)
}

/// How to find out whether the default branch has it.
fn clean_copy(main: &str) -> String {
    format!(
        "To find out, run it on a clean copy of {main} and report that: add --seen --at COMMIT, or --passed --at COMMIT if it passes.\n"
    )
}

fn over(over: &Over, main: &str) -> String {
    let commit = short_commit(&over.commit);
    match &over.cause {
        Some(why) => format!(
            "is fixed on {main} in {commit}, by {}: {}",
            who(over.by.as_deref()),
            cause(why)
        ),
        None => format!(
            "passes on {main} at {commit}, as {} saw.",
            who(over.by.as_deref())
        ),
    }
}

/// What the evidence says, reason first and never more than it shows.
fn because(verdict: &Verdict<'_>, test: &str, own: &Run, main: &str) -> String {
    let test = name(test);
    match verdict {
        Verdict::Fixed(o) => format!(
            "{test} {} Your branch doesn't have that commit: rebase, then run it again.\n",
            over(o, main)
        ),
        Verdict::Default(commit) if own.on_default() => {
            format!(
                "{test} fails on {main} itself, at {}.\n",
                short_commit(commit)
            )
        }
        Verdict::Default(commit) => format!(
            "Not yours: {test} also fails on {main} itself, at {}, which your branch is built on.\n",
            short_commit(commit)
        ),
        Verdict::BothWays(commit) => format!(
            "{test} goes both ways: at {} it has passed and failed. It may be flaky, or depend on where it runs. Run it again before you change code for it.\n",
            short_commit(commit)
        ),
        Verdict::NotYours(by) => format!(
            "Probably not yours. {test} also fails for {}.\nThey changed none of the files you did, and started from the same commit of {main}, {}.\n{}",
            sessions(by),
            short_commit(&by[0].run.base),
            clean_copy(main)
        ),
        Verdict::SameFiles(by) => {
            let mut files: Vec<String> = by.iter().flat_map(|r| r.shared.clone()).collect();
            files.sort();
            files.dedup();
            let files: Vec<String> = files.iter().map(|f| field(f, 200)).collect();
            format!(
                "{test} also fails for {}, who changed the same files: {}. Compare your changes there first.\n",
                sessions(by),
                some(&files)
            )
        }
        Verdict::Elsewhere(by) => {
            let clean = by.iter().find(|r| r.run.on_default());
            let from = match clean {
                Some(r) => format!(
                    "{} saw it fail on {main} itself, at {}, which your branch doesn't have.",
                    whoever(r.by.as_deref()),
                    short_commit(&r.run.commit)
                ),
                None => format!(
                    "They changed none of the files you did, but started from another commit of {main}."
                ),
            };
            format!(
                "{test} also fails for {}. {from} So it may not be yours.\n{}",
                sessions(by),
                clean_copy(main)
            )
        }
        Verdict::Alone(None) => format!(
            "Nobody else has reported {test}. That may only mean nobody else ran it.\n{}",
            clean_copy(main)
        ),
        Verdict::Alone(Some(o)) => format!(
            "Nobody else reports {test} now. It {} Your branch has that commit, so look at your own changes first.\n",
            over(o, main)
        ),
    }
}

fn fixing(fixing: &Fixing) -> String {
    if fixing.own {
        return "You are fixing it. That lasts until your branch lands, your session ends or you add --release.\n".into();
    }
    let by = whoever(fixing.by.as_deref());
    let why = cause(&fixing.cause);
    if fixing.offline {
        format!(
            "{by} said it is fixing it, and isn't listening now: {why} You can take over with --fixing \"why it fails\".\n"
        )
    } else {
        format!("{by} is fixing it: {why}\n")
    }
}

/// The answer to `substate fails TEST`.
pub fn answered(
    test: &Test,
    answer: &Answer,
    verdict: &Verdict<'_>,
    own: &Run,
    main: &str,
) -> String {
    let mut text = because(verdict, &test.name, own, main);
    let others = match verdict {
        Verdict::Default(_) | Verdict::NotYours(_) | Verdict::Elsewhere(_) => true,
        Verdict::Fixed(_) | Verdict::BothWays(_) | Verdict::SameFiles(_) | Verdict::Alone(_) => {
            false
        }
    };
    let red = matches!(verdict, Verdict::Default(_));
    if let Some(fixer) = answer.fixer.as_deref().filter(|_| red) {
        let _ = writeln!(text, "Getting {main} green is {}'s work now.", named(fixer));
    }
    match &test.fixing {
        Some(who) => text.push_str(&fixing(who)),
        None if others => text.push_str(
            "Nobody has said they are fixing it. If you do, add --fixing \"why it fails\".\n",
        ),
        None => {}
    }
    if failing(test).any(|r| r.own) {
        if others && !test.fixing.as_ref().is_some_and(|f| f.own) {
            let _ = writeln!(text, "You'll be woken when it is fixed on {main}.");
        }
    } else if !matches!(verdict, Verdict::Fixed(_)) {
        let _ = writeln!(
            text,
            "This reported nothing. If it fails for you, add --seen: others can then see that, and you'll be woken when it is fixed on {main}."
        );
    }
    if !answer.similar.is_empty() {
        let names: Vec<String> = answer.similar.iter().map(|n| name(n)).collect();
        let _ = writeln!(
            text,
            "Reported under a similar name, perhaps the same test: {}",
            names.join(", ")
        );
    }
    text
}

/// What `--fixing` did.
pub fn claimed(test: &Test) -> String {
    match &test.fixing {
        Some(f) if f.own => format!(
            "You are fixing {}. Whoever it fails for is told, and woken when your branch lands.\n",
            name(&test.name)
        ),
        Some(f) => format!("Someone was first. {}", fixing(f)),
        None => String::new(),
    }
}

/// What `--passed` recorded.
pub fn passed(test: &Test, ended: bool, commit: &str, on_default: bool, main: &str) -> String {
    let (name, commit) = (name(&test.name), short_commit(commit));
    if ended {
        return format!(
            "Noted: {name} passes on {main} at {commit}. Whoever it failed for is told.\n"
        );
    }
    let mut text = format!("Noted: {name} passes at {commit}.\n");
    let others: Vec<&Report> = failing(test).filter(|r| !r.own).collect();
    if !others.is_empty() {
        let why = if on_default {
            format!(", at or after that commit of {main}")
        } else {
            String::new()
        };
        let _ = writeln!(text, "It still fails for {}{why}.", sessions(&others));
    }
    if let Some(f) = test.fixing.as_ref().filter(|f| f.own) {
        text.push_str(&fixing(f));
    }
    text
}

fn ago(at: u64, now: u64) -> String {
    match now.saturating_sub(at) / 60 {
        0 => "just now".into(),
        minutes @ 1..60 => format!("{minutes} min ago"),
        minutes @ 60..1440 => format!("{} h ago", minutes / 60),
        minutes => format!("{} d ago", minutes / 1440),
    }
}

/// `substate fails`: each test that fails for someone, and who fixes it.
pub fn listed(tests: &[Test], main: &str, now: u64) -> String {
    let failing: Vec<(&Test, Vec<&Report>)> = tests
        .iter()
        .map(|test| (test, failing(test).collect::<Vec<_>>()))
        .filter(|(_, by)| !by.is_empty())
        .collect();
    if failing.is_empty() {
        return "No failing tests reported.\n".into();
    }
    let mut text = String::new();
    for (test, by) in failing.iter().take(LISTED) {
        let names: Vec<String> = by
            .iter()
            .map(|r| {
                if r.own {
                    "you".into()
                } else {
                    who(r.by.as_deref())
                }
            })
            .collect();
        let _ = writeln!(
            text,
            "{}\n  fails for {}, {}",
            name(&test.name),
            some(&names),
            ago(by[0].at, now)
        );
        let clean = |r: &&Report| !r.passed && r.stands && r.run.on_default();
        if let Some(r) = test.reports.iter().find(clean) {
            let _ = writeln!(
                text,
                "  on {main} itself at {}",
                short_commit(&r.run.commit)
            );
        }
        if let Some(f) = &test.fixing {
            let _ = write!(text, "  {}", fixing(f));
        }
    }
    if failing.len() > LISTED {
        let _ = writeln!(text, "{} more.", failing.len() - LISTED);
    }
    text
}

/// One line of a wake. `lacks` is that the branch doesn't have the commit
/// where it is over.
pub fn told(news: &News, lacks: bool, main: &str) -> String {
    let test = name(&news.test);
    match &news.what {
        What::Over(o) if lacks => format!(
            "Test {test} {} Your branch doesn't have that commit: rebase, then run it again.\n",
            over(o, main)
        ),
        What::Over(o) => format!(
            "Test {test} {} Your branch has that commit, so if it still fails, look at your own changes first.\n",
            over(o, main)
        ),
        What::Default { commit } => format!(
            "Test {test} isn't yours: it also fails on {main} itself, at {}, which your branch is built on.\n",
            short_commit(commit)
        ),
        What::Fixing { by, cause: why } => format!(
            "{} is fixing test {test}: {}\n",
            whoever(by.as_deref()),
            cause(why)
        ),
        What::Stopped { by } => format!(
            "{} no longer fixes test {test}. Nobody does now.\n",
            whoever(by.as_deref())
        ),
    }
}

#[test]
fn text_from_others_stays_on_its_line_and_says_whose_it_is() {
    let news = News {
        id: 1,
        test: "a\u{202e}b".into(),
        what: What::Fixing {
            by: Some("export".into()),
            cause: "It\nbroke".into(),
        },
    };
    let text = told(&news, false, "main");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert_eq!(text, "export is fixing test a�b: \"It�broke\"\n");
}
