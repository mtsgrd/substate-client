use super::{GitObserver, Observer, Trigger, change_channel, is_read};
use notify::{Event, EventKind, event::Flag};

use crate::testing::{
    Checkout, FILE, ORIGINAL, Repo, Watch, commits, edited, files, git, insertions, lines, ranges,
};

mod bases;
mod labels;
mod landed;
#[cfg(unix)]
mod live;
mod origins;
mod remotes;
#[cfg(unix)]
mod setup;
mod transitions;

const GITHUB: &str = "git@github.com:Team/Project.git";
const INSERTED: &str = "inserted\none\ntwo\nthree\nfour\nfive\nsix\nseven\n";

#[test]
fn branch_index_and_worktree_use_the_same_base_lines() {
    let repo = Repo::new();
    repo.save(FILE, &edited(&[("one", "ONE\nextra")]));
    repo.stage(FILE, "ONE\nextra\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\n");
    repo.write(FILE, "ONE\nextra\ntwo\nTHREE\nFOUR\nfive\nsix\n");
    // A diverging default branch must not report someone else's changes.
    repo.main.save("old", "main only\n");
    let work = repo.scan();
    assert_eq!(work.base, repo.base);
    assert_eq!(work.files, files([(FILE, "1-2 3-5 7-8")]));
}

#[test]
fn staged_edits_survive_an_unstaged_restore_without_duplicate_ranges() {
    let repo = Repo::new();
    repo.stage(FILE, &edited(&[("one", "ONE"), ("two", "TWO")]));
    repo.write(FILE, &edited(&[("two", "TWO"), ("three", "THREE")]));
    repo.stage("old", "staged\n");
    repo.write("old", "old\n");
    assert_eq!(repo.scan().files, files([(FILE, "1-4"), ("old", "1-2")]));
}

#[test]
fn untracked_is_opt_in_and_respects_standard_excludes() {
    let repo = Repo::new();
    for path in ["src/public", "private.txt", "local-only"] {
        repo.write(path, "new\n");
    }
    repo.main.write(".git/info/exclude", "local-only\n");
    let (watch, tracked) = repo.watching();
    let all = watch.untracked().next();
    assert_eq!(tracked.files, files([]));
    assert_eq!(all.files, files([("src/public", "?")]));
}

#[test]
fn renames_and_binary_do_not_invent_lines_and_insertions_touch_their_neighbours() {
    let (repo, renamed) = (Repo::new(), "renamed \"file\" β");
    git(&repo.linked, &["mv", "old", renamed]);
    repo.write("data", "\0changed");
    repo.write(FILE, INSERTED);
    repo.stage("empty", "");
    let work = repo.scan();
    assert_eq!(
        work.insertions,
        insertions([(FILE, "1-1"), (renamed, "1-1")])
    );
    assert_eq!(
        work.files,
        files([
            ("old", "1-2"),
            (FILE, "1-1"),
            (renamed, "?"),
            ("empty", "?"),
            ("data", "?")
        ])
    );
}

#[test]
fn inserted_lines_follow_the_worktree_and_touch_the_base_lines_beside_them() {
    let repo = Repo::new();
    repo.stage(FILE, &format!("{ORIGINAL}staged only\n"));
    let mut watch = repo.watch();
    for (changes, inserted, touched) in [
        (&[][..], insertions([]), "7-8"),
        (
            &[("two", "two\nnew\nmore")],
            insertions([(FILE, "3-4")]),
            "2-3 7-8",
        ),
        // The change to line 6 reaches line 7, beside the insertion.
        (
            &[("two", "two\nnew"), ("six", "6")],
            insertions([(FILE, "3-3")]),
            "2-3 6-8",
        ),
    ] {
        repo.write(FILE, &edited(changes));
        let work = watch.next();
        assert_eq!(
            (work.insertions, work.files),
            (inserted, files([(FILE, touched)]))
        );
    }
}

#[test]
fn a_file_replaced_by_a_rename_wakes() {
    let repo = Repo::new();
    let (mut watch, before) = repo.watching();
    repo.write("private.log", "noise");
    repo.write("unsaved", "replacement\n");
    std::fs::rename(repo.linked.join("unsaved"), repo.linked.join(FILE)).unwrap();
    let after = watch.next();
    assert_eq!(after.files, files([(FILE, "1-8")]));
    assert_ne!(before.report, after.report);
}

#[test]
fn a_revert_wakes_and_clears() {
    let repo = Repo::new();
    repo.write(FILE, "replacement\n");
    let (mut watch, before) = repo.watching();
    repo.write(FILE, ORIGINAL);
    let after = watch.next();
    assert_eq!(after.files, files([]));
    assert_ne!(before.report, after.report);
}

#[test]
fn an_edit_to_the_index_alone_wakes() {
    let repo = Repo::new();
    let (mut watch, _) = repo.watching();
    // Only the linked worktree's index changes. The file stays in place.
    repo.git("rm --cached old");
    assert_eq!(watch.next().files, files([("old", "1-2")]));
}

#[test]
fn reconnect_reconciles_without_consuming_any_events() {
    let repo = Repo::new();
    let mut watch = repo.watch();
    let [clean, changed, again, reverted] =
        ["old", "changed", "another change", "old"].map(|text| {
            repo.write("old", &format!("{text}\n"));
            watch.scan()
        });
    assert_ne!(clean.report, changed.report);
    assert_eq!(changed.files, files([("old", "1-2")]));
    // Same ranges and base, different contents. No new report.
    assert_eq!(again, changed);
    assert_eq!(reverted.files, files([]));
}

/// A watch that has reported and hears only of the events sent to it.
fn deaf(repo: &Repo) -> (Watch, Trigger) {
    let (mut watch, _) = repo.watching();
    let (signal, events) = change_channel();
    watch.observer().scan.changes = events;
    (watch, signal)
}

#[test]
fn overflow_recovers_missed_edits() {
    let repo = Repo::new();
    let (mut watch, signal) = deaf(&repo);
    repo.write("old", "new\n");
    repo.delete(FILE);
    signal.event(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    assert_eq!(watch.next().files, files([("old", "1-2"), (FILE, "1-8")]));
}

#[test]
fn events_that_change_nothing_give_no_report_and_the_last_one_ends_the_watch() {
    let repo = Repo::new();
    let (mut watch, signal) = deaf(&repo);
    repo.write("private", "ignored\n");
    for _ in 0..100 {
        signal.event(Ok(Event::new(EventKind::Any)));
    }
    drop(signal);
    assert_eq!(watch.observer().next_snapshot().unwrap(), None);
}

#[test]
fn a_first_scan_that_fails_can_be_tried_again() {
    let repo = Repo::new();
    let mut watch = Watch::on(GitObserver::new(&repo.linked, "missing"));
    let error = watch.observer().next_snapshot().unwrap_err();
    repo.git("branch missing");
    repo.write("old", "edited\n");
    let work = watch.next();
    assert_eq!(error.to_string(), "git merge-base failed");
    assert_eq!(work.files, files([("old", "1-2")]));
}

#[test]
fn a_later_scan_that_fails_reports_no_clear() {
    let repo = Repo::new();
    repo.write("old", "edited\n");
    let (mut watch, before) = repo.watching();
    repo.git("branch -m main away");
    let failed = watch.observer().rescan();
    repo.git("branch -m away main");
    assert!(failed.is_err());
    assert_eq!(watch.scan(), before);
}

#[cfg(unix)]
#[test]
fn type_changes_do_not_shift_later_hunks() {
    let repo = Repo::new();
    repo.delete("data");
    std::os::unix::fs::symlink("old", repo.linked.join("data")).unwrap();
    repo.write(FILE, &edited(&[("two", "TWO")]));
    assert_eq!(repo.scan().files, files([("data", "?"), (FILE, "2-3")]));
}
