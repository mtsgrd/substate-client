//! What a session can conclude from who else a test fails for. Every
//! verdict rests on runs someone reported and on Git here, and claims no
//! more than they show.
use std::collections::BTreeSet;
use substate_protocol::failures::{Over, Report, Run, Test};

/// Whether the first commit is in the history of the second, or None if
/// this checkout lacks one.
pub type Holds<'a> = &'a dyn Fn(&str, &str) -> Option<bool>;

#[derive(Debug, PartialEq)]
pub enum Verdict<'a> {
    /// It is over on the default branch, in a commit this one lacks.
    Fixed(&'a Over),
    /// It fails on the default branch, at a commit this one has.
    Default(&'a str),
    /// It has passed and failed at this commit with nothing changed.
    BothWays(&'a str),
    /// It fails for others who started from the same commit and share no
    /// changed file.
    NotYours(Vec<&'a Report>),
    /// It fails for others who changed some of the same files.
    SameFiles(Vec<&'a Report>),
    /// It fails for others who started elsewhere.
    Elsewhere(Vec<&'a Report>),
    /// Nobody else reported it. Someone may have seen it pass on the default
    /// branch, at a commit this one has.
    Alone(Option<&'a Over>),
}

/// The sessions the test fails for now, by their last run, newest first.
pub fn failing(test: &Test) -> impl Iterator<Item = &Report> {
    let mut seen = BTreeSet::new();
    test.reports
        .iter()
        .filter(move |r| seen.insert(r.session))
        .filter(|r| !r.passed && r.stands)
}

/// The commit at which it both passed and failed as committed, if `which`.
fn both_ways(test: &Test, which: impl Fn(&Run) -> bool) -> Option<&str> {
    let at = |passed| {
        let runs = test.reports.iter().filter(move |r| r.passed == passed);
        runs.filter(|r| !r.run.edited && which(&r.run))
            .map(|r| r.run.commit.as_str())
    };
    let passed: BTreeSet<&str> = at(true).collect();
    at(false).find(|commit| passed.contains(commit))
}

/// Judge the asking session's failing `run` by every report of the test.
pub fn judge<'a>(test: &'a Test, run: &'a Run, holds: Holds<'_>) -> Verdict<'a> {
    let has = |commit: &str| holds(commit, &run.commit) == Some(true);
    // Where it fails again on the default branch it isn't over.
    let over = test.over.as_ref().filter(|over| {
        let mut again = test
            .reports
            .iter()
            .filter(|r| !r.passed && r.run.on_default());
        !again.any(|r| holds(&over.commit, &r.run.commit) == Some(true))
    });
    if let Some(over) = over.filter(|over| !has(&over.commit)) {
        return Verdict::Fixed(over);
    }
    // A run without what ended it says nothing of now.
    let current = |run: &Run| over.is_none_or(|o| holds(&o.commit, &run.base) != Some(false));
    let on_default = test
        .reports
        .iter()
        .find(|r| !r.passed && r.run.on_default() && current(&r.run) && has(&r.run.commit));
    if let Some(commit) = both_ways(test, |run| {
        current(run) && on_default.is_none_or(|r| r.run.commit == run.commit)
    }) {
        return Verdict::BothWays(commit);
    }
    if let Some(report) = on_default {
        return Verdict::Default(&report.run.commit);
    }
    let others: Vec<&Report> = failing(test)
        .filter(|r| !r.own && current(&r.run))
        .collect();
    let (alike, others): (Vec<_>, Vec<_>) = others
        .into_iter()
        .partition(|r| r.run.base == run.base && r.shared.is_empty());
    if !alike.is_empty() {
        // Passing there too, it can't be that commit alone.
        return match over.filter(|o| o.cause.is_none() && o.commit == run.base) {
            Some(over) => Verdict::BothWays(&over.commit),
            None => Verdict::NotYours(alike),
        };
    }
    let (same, elsewhere): (Vec<_>, Vec<_>) =
        others.into_iter().partition(|r| !r.shared.is_empty());
    if !same.is_empty() {
        Verdict::SameFiles(same)
    } else if !elsewhere.is_empty() {
        Verdict::Elsewhere(elsewhere)
    } else {
        Verdict::Alone(over.filter(|over| over.cause.is_none()))
    }
}

/// Whether passing in `run` ends the failure for everyone: it is a commit of
/// the default branch no older than any the test fails on or on top of.
pub fn ends(test: Option<&Test>, run: &Run, holds: Holds<'_>) -> bool {
    let older = |commit: &str| holds(commit, &run.commit) == Some(true);
    run.on_default()
        && test.is_none_or(|test| {
            let mut clean = test
                .reports
                .iter()
                .filter(|r| !r.passed && r.stands && r.run.on_default());
            clean.all(|r| r.run.commit != run.commit && older(&r.run.commit))
                && failing(test).all(|r| older(&r.run.base))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Commits `1` to `9` are the default branch, in order. `b3` is a
    /// branch's commit on `3`. Anything else isn't here.
    fn holds(commit: &str, of: &str) -> Option<bool> {
        let place = |name: &str| -> Option<(bool, u32)> {
            let branch = name.starts_with('b');
            Some((branch, name.trim_start_matches('b').parse().ok()?))
        };
        let ((branch, at), (_, tip)) = (place(commit)?, place(of)?);
        Some(commit == of || (!branch && at <= tip))
    }

    fn run(commit: &str) -> Run {
        Run {
            commit: commit.into(),
            base: commit.trim_start_matches('b').into(),
            edited: false,
        }
    }

    fn report(session: u32, commit: &str, passed: bool) -> Report {
        Report {
            by: Some(format!("s{session}")),
            session,
            own: session == 0,
            run: run(commit),
            passed,
            at: 0,
            stands: true,
            shared: vec![],
        }
    }

    fn sharing(session: u32, commit: &str) -> Report {
        let shared = vec!["src/a.rs".into()];
        let report = report(session, commit, false);
        Report { shared, ..report }
    }

    fn over(commit: &str, cause: Option<&str>) -> Over {
        Over {
            commit: commit.into(),
            by: None,
            cause: cause.map(str::to_owned),
            at: 0,
        }
    }

    fn test(reports: Vec<Report>, over: Option<Over>) -> Test {
        Test {
            name: "t".into(),
            reports,
            fixing: None,
            over,
        }
    }

    /// The verdict's kind and what it names, for one word per case.
    fn say(reports: Vec<Report>, over: Option<Over>, commit: &str) -> String {
        let (test, run) = (test(reports, over), run(commit));
        let names = |reports: Vec<&Report>| {
            let by = reports.iter().filter_map(|r| r.by.clone());
            by.collect::<Vec<_>>().join(" ")
        };
        match judge(&test, &run, &holds) {
            Verdict::Fixed(over) => format!("fixed {}", over.commit),
            Verdict::Default(commit) => format!("default {commit}"),
            Verdict::BothWays(commit) => format!("both {commit}"),
            Verdict::NotYours(by) => format!("not yours {}", names(by)),
            Verdict::SameFiles(by) => format!("same files {}", names(by)),
            Verdict::Elsewhere(by) => format!("elsewhere {}", names(by)),
            Verdict::Alone(None) => "alone".into(),
            Verdict::Alone(Some(over)) => format!("alone, passes at {}", over.commit),
        }
    }

    #[test]
    fn nobody_else_is_no_word_that_it_is_yours() {
        // One who has seen it pass since is not one it fails for.
        let passes = vec![report(1, "b4", true), report(1, "b3", false)];
        for seen in [vec![report(0, "b3", false)], passes] {
            assert_eq!(say(seen, None, "b3"), "alone");
        }
    }

    #[test]
    fn others_count_by_where_they_started_and_what_they_changed() {
        let (alike, same, later) = (report(1, "b3", false), sharing(2, "b3"), sharing(3, "b4"));
        let elsewhere = report(4, "b5", false);
        for (seen, expected) in [
            (vec![same.clone(), alike, later], "not yours s1"),
            (vec![same, elsewhere.clone()], "same files s2"),
            (vec![elsewhere], "elsewhere s4"),
        ] {
            assert_eq!(say(seen, None, "b3"), expected);
        }
    }

    #[test]
    fn the_default_branch_has_it_only_at_a_commit_yours_holds() {
        let clean = || report(1, "4", false);
        let mut edited = clean();
        edited.run.edited = true;
        // Its own clean run shows it as well as another's.
        let own = report(0, "3", false);
        for (seen, commit, expected) in [
            (clean(), "b5", "default 4"),
            (clean(), "b3", "elsewhere s1"),
            (edited, "b4", "not yours s1"),
            (own, "3", "default 3"),
        ] {
            assert_eq!(say(vec![seen], None, commit), expected);
        }
    }

    #[test]
    fn passing_and_failing_at_one_commit_goes_both_ways() {
        let both = |commit| vec![report(1, commit, true), report(2, commit, false)];
        assert_eq!(say(both("4"), None, "b5"), "both 4");
        assert_eq!(say(both("b3"), None, "b5"), "both b3");
    }

    #[test]
    fn passing_where_both_started_and_still_failing_goes_both_ways() {
        let seen = vec![report(1, "b4", false)];
        assert_eq!(say(seen, Some(over("4", None)), "b4"), "both 4");
    }

    #[test]
    fn a_test_flaky_once_is_broken_by_a_later_commit() {
        let flaky = [report(2, "3", true), report(3, "3", false)];
        let seen = [&[report(1, "5", false)], &flaky[..]].concat();
        assert_eq!(say(seen, None, "b6"), "default 5");
    }

    #[test]
    fn a_fix_counts_where_it_is_missing() {
        // One not fetched here yet can't be in this branch.
        for commit in ["5", "new"] {
            let seen = vec![report(1, "b4", false), report(2, "4", false)];
            let fix = Some(over(commit, Some("Rounding.")));
            assert_eq!(say(seen, fix, "b4"), format!("fixed {commit}"));
        }
    }

    #[test]
    fn with_the_fix_what_failed_without_it_says_nothing() {
        for (cause, expected) in [(Some("Rounding."), "alone"), (None, "alone, passes at 5")] {
            let seen = vec![report(1, "b4", false), report(2, "4", false)];
            assert_eq!(say(seen, Some(over("5", cause)), "b6"), expected);
        }
    }

    #[test]
    fn a_fix_no_longer_counts_once_it_fails_there_again() {
        for (commit, expected) in [("b7", "default 7"), ("b4", "elsewhere s3")] {
            let fix = Some(over("5", Some("Rounding.")));
            assert_eq!(say(vec![report(3, "7", false)], fix, commit), expected);
        }
    }

    #[test]
    fn only_a_pass_past_every_failure_ends_it() {
        let ended = |reports, commit| ends(Some(&test(reports, None)), &run(commit), &holds);
        assert!(ends(None, &run("4"), &holds));
        assert!(!ends(None, &run("b4"), &holds));
        assert!(ended(vec![report(1, "b4", false)], "4"));
        assert!(!ended(vec![report(1, "b5", false)], "4"));
        assert!(!ended(vec![report(1, "bnew", false)], "4"));
        // Passing where it failed is flaky, not over.
        assert!(!ended(vec![report(1, "4", false)], "4"));
        assert!(ended(vec![report(1, "4", false)], "5"));
    }
}
