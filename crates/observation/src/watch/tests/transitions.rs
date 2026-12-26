#[cfg(unix)]
use super::live::{live, next};
use super::{Checkout, FILE, GITHUB, ORIGINAL, Repo, commits, edited, files, git};

// Invoke Git once from inside the worktree diff, after HEAD was read. A
// one-shot filter also works when the inner command itself runs filters.
fn during_diff(repo: &Repo, command: &str) {
    let me = "-c user.name=Test -c user.email=test@example.test";
    let filter = format!("if test -f armed; then rm armed && git {me} {command} >&2; fi; cat");
    git(
        &repo.linked,
        &["config", "filter.transition.clean", &filter],
    );
    repo.write(".gitattributes", "old filter=transition\n");
    repo.write("armed", "");
    repo.write("old", "edited during checkout\n");
}

/// A watched checkout with one commit and one uncommitted edit.
fn half_committed() -> (Repo, super::Watch) {
    let repo = Repo::new();
    repo.save(FILE, &edited(&[("six", "SIX")]));
    repo.write("old", "uncommitted\n");
    let (watch, _) = repo.watching();
    (repo, watch)
}

#[test]
fn rebase_with_autostash_moves_ranges_and_keeps_uncommitted_work() {
    let (repo, mut watch) = half_committed();
    let base = repo.main.save(FILE, &format!("zero\n{ORIGINAL}"));
    repo.git("rebase --autostash main");
    let after = watch.next();
    assert_eq!(after.base, base);
    assert_eq!(after.files, files([(FILE, "7-8"), ("old", "1-2")]));
    assert_eq!(after.origins, commits([(FILE, &repo.head())]));
}

#[test]
fn a_switch_leaves_the_commits_behind_and_takes_uncommitted_work_along() {
    let (repo, mut watch) = half_committed();
    repo.git("switch -c another main");
    let switched = watch.next();
    assert_eq!(switched.files, files([("old", "1-2")]));
    assert_eq!(switched.origins, commits([]));
}

/// Rebase topic until a conflict in `old` stops it, which leaves the linked
/// worktree detached.
fn stopped_rebase(repo: &Repo) {
    let rebase = std::process::Command::new("git")
        .current_dir(&repo.linked)
        .args(["rebase", "main"])
        .output()
        .unwrap();
    assert_eq!(rebase.status.code(), Some(1));
    repo.git("rev-parse REBASE_HEAD");
}

/// Topic and main with different commits to `old`.
fn conflicting() -> Repo {
    let repo = Repo::new();
    repo.remote("origin", GITHUB, "main", "HEAD");
    repo.save("old", "topic\n");
    repo.main.save("old", "upstream\n");
    repo
}

#[test]
fn conflict_markers_leave_the_last_report_standing() {
    let repo = conflicting();
    let (mut watch, before) = repo.watching();
    stopped_rebase(&repo);
    // Rather than ranges nobody can compare.
    assert_eq!(watch.scan(), before);
}

#[test]
fn a_resolution_and_edits_beside_it_wake_during_a_rebase() {
    let repo = conflicting();
    let (mut watch, _) = repo.watching();
    stopped_rebase(&repo);
    watch.scan();
    repo.write(FILE, &edited(&[("two", "TWO")]));
    repo.stage("old", "resolved\n");
    let work = watch.next();
    assert_eq!(
        (work.files, work.origins),
        (files([("old", "1-2"), (FILE, "2-3")]), commits([]))
    );
}

#[test]
fn a_continued_rebase_reattaches_to_the_branch() {
    let repo = conflicting();
    let (mut watch, before) = repo.watching();
    stopped_rebase(&repo);
    repo.stage("old", "resolved\n");
    repo.git("-c core.editor=true rebase --continue");
    let done = watch.next();
    assert_eq!(
        (done.branch.as_deref(), done.files),
        (Some("topic"), before.files)
    );
    assert_eq!(done.origins, commits([("old", &repo.head())]));
}

#[test]
fn switching_during_diff_never_publishes_files_under_the_previous_branch() {
    let repo = Repo::new();
    // Both branches point at the same commit, so a SHA check alone misses it.
    repo.git("branch second");
    let (mut watch, before) = repo.watching();
    during_diff(&repo, "switch second");
    let raced = watch.observer().rescan();
    assert_eq!(repo.git("branch --show-current"), "second");
    assert!(raced.is_err());
    assert_eq!(watch.observer().scan.last.as_ref(), Some(&before));
}

#[test]
fn a_scan_crossed_by_a_switch_is_made_up_for_under_the_new_branch() {
    let repo = Repo::new();
    repo.git("branch second");
    let (mut watch, _) = repo.watching();
    during_diff(&repo, "switch second");
    let work = watch.next();
    assert_eq!(work.branch.as_deref(), Some("second"));
    assert_eq!(work.files, files([("old", "1-2")]));
}

/// A watch on a checkout whose index and files Git replaces during its next
/// scan. The branch and commit stay fixed, so only the index reveals that
/// the worktree and cached diffs straddle a restore.
fn restored_during_diff() -> (Repo, super::Watch, substate_protocol::WorkingSet) {
    let repo = Repo::new();
    repo.side("replacement", FILE, &edited(&[("two", "TWO")]));
    repo.git("switch topic");
    let (watch, before) = repo.watching();
    during_diff(
        &repo,
        "restore --source replacement --staged --worktree -- .",
    );
    (repo, watch, before)
}

#[cfg(unix)]
#[test]
fn restoring_the_index_and_disk_during_diff_never_combines_two_states() {
    let (repo, mut watch, before) = restored_during_diff();
    let raced = watch.observer().rescan();
    assert_eq!(repo.git("diff --cached --name-only"), FILE);
    assert!(raced.is_err());
    assert_eq!(watch.observer().scan.last.as_ref(), Some(&before));
}

#[cfg(unix)]
#[test]
fn a_scan_crossed_by_a_restore_is_made_up_for() {
    let (_repo, mut watch, _) = restored_during_diff();
    assert_eq!(watch.next().files, files([(FILE, "2-3")]));
}

#[cfg(unix)]
#[test]
fn live_rebase_during_diff_reports_only_the_new_base() {
    let repo = Repo::new();
    let base = repo.main.save(FILE, &format!("zero\n{ORIGINAL}"));
    during_diff(&repo, "rebase --autostash main");
    let (observer, work) = live(&repo, false);
    let print = observer
        .fingerprints()
        .get(&base, "old", super::lines(1, 2));
    assert_eq!(
        (repo.head(), work.base, work.files),
        (base.clone(), base, files([("old", "1-2")]))
    );
    assert!(observer.fingerprints().dirty("old") && print.is_some());
}

#[cfg(unix)]
#[test]
fn a_commit_during_diff_is_an_ordinary_change_not_a_gap() {
    let repo = Repo::new();
    let (mut observer, _) = live(&repo, false);
    during_diff(&repo, "commit -qam during");
    let (work, recovery) = next(&mut observer);
    assert_eq!(repo.git("log -1 --format=%s"), "during");
    assert_eq!(
        (work.origins, recovery),
        (commits([("old", &repo.head())]), false)
    );
}

/// Put another worktree where the linked one was, which moves away.
fn replace(repo: &Repo) {
    let path = repo.linked.to_str().unwrap();
    git(&repo.main, &["worktree", "move", path, "../moved"]);
    git(&repo.main, &["worktree", "add", "-b", "replacement", path]);
}

#[test]
fn a_replacement_worktree_at_the_same_path_cannot_inherit_the_watch() {
    let repo = Repo::new();
    let (mut watch, before) = repo.watching();
    replace(&repo);
    assert!(watch.observer().rescan().is_err());
    assert_eq!(watch.observer().scan.last.as_ref(), Some(&before));
}

#[test]
fn a_worktree_moved_back_to_its_path_has_its_watch_again() {
    let repo = Repo::new();
    repo.write("old", "active work\n");
    let (mut watch, before) = repo.watching();
    replace(&repo);
    let path = repo.linked.to_str().unwrap();
    git(&repo.main, &["worktree", "remove", path]);
    git(&repo.main, &["worktree", "move", "../moved", path]);
    assert_eq!(watch.scan(), before);
}

/// Make the linked worktree anew, on the same branch and at the same path.
#[cfg(unix)]
fn recreate(repo: &Repo) {
    let path = repo.linked.to_str().unwrap();
    let dir = repo.git("rev-parse --absolute-git-dir");
    git(&repo.main, &["worktree", "remove", path]);
    git(&repo.main, &["worktree", "add", path, "topic"]);
    assert_eq!(repo.git("rev-parse --absolute-git-dir"), dir);
}

#[cfg(unix)]
#[test]
fn recreating_the_same_branch_and_git_directory_needs_a_new_watch() {
    let repo = Repo::new();
    let (mut watch, before) = repo.watching();
    recreate(&repo);
    repo.write("old", "new checkout\n");
    assert!(watch.observer().rescan().is_err());
    assert_eq!(watch.observer().scan.last.as_ref(), Some(&before));
    assert_eq!(repo.scan().files, files([("old", "1-2")]));
}
