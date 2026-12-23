use super::{FILE, ORIGINAL, Repo, git, lines, next};
use std::fs;

// Invoke Git once from inside the worktree diff, after HEAD was read. A
// one-shot filter also works when the inner command itself runs filters.
fn during_diff(repo: &Repo, command: &str) {
    repo.write(".gitattributes", "old filter=transition\n");
    repo.git(&[
        "config",
        "filter.transition.clean",
        &format!("if test -f armed; then rm armed && git {command} >&2; fi; cat"),
    ]);
    repo.write("armed", "");
    repo.write("old", "edited during checkout\n");
}

#[test]
fn rebase_with_autostash_moves_ranges_and_keeps_uncommitted_work() {
    let repo = Repo::new();
    repo.write(FILE, &ORIGINAL.replace("six", "SIX"));
    repo.git(&["commit", "-am", "topic"]);
    repo.write("old", "uncommitted\n");
    let (observer, before) = next(repo.observe());
    assert_eq!(before.files[FILE], Some(vec![lines(6, 7)]));

    fs::write(repo.main.join(FILE), format!("zero\n{ORIGINAL}")).unwrap();
    git(&repo.main, &["commit", "-am", "shift the base"]);
    let base = git(&repo.main, &["rev-parse", "HEAD"]);
    repo.git(&["rebase", "--autostash", "main"]);
    let (observer, after) = next(observer);
    assert_eq!(after.base, base);
    assert_eq!(after.files[FILE], Some(vec![lines(7, 8)]));
    assert_eq!(after.files["old"], Some(vec![lines(1, 2)]));
    assert_ne!(before.origins[FILE], after.origins[FILE]);
    assert_eq!(after.origins[FILE], repo.git(&["rev-parse", "HEAD"]));
    assert!(!after.origins.contains_key("old"));

    repo.git(&["switch", "-c", "another", "main"]);
    let (_, switched) = next(observer);
    assert_eq!(
        switched.files,
        [("old".into(), after.files["old"].clone())].into()
    );
    assert!(switched.origins.is_empty());
}

#[test]
fn rebase_conflict_tracks_resolution_edits_and_reattaches_to_the_branch() {
    let repo = Repo::new();
    repo.remote("origin", "git@github.com:team/test.git", "main", &repo.base);
    repo.write("old", "topic\n");
    repo.git(&["commit", "-am", "topic"]);
    let (observer, before) = next(repo.observe());
    fs::write(repo.main.join("old"), "upstream\n").unwrap();
    git(&repo.main, &["commit", "-am", "conflict"]);
    // A real content conflict leaves the linked worktree detached.
    let paused = std::process::Command::new("git")
        .current_dir(&repo.linked)
        .args(["rebase", "main"])
        .output()
        .unwrap();
    assert_eq!(paused.status.code(), Some(1));
    assert_eq!(
        repo.git(&["rev-parse", "REBASE_HEAD"]),
        before.origins["old"]
    );
    // Conflict markers are no edit yet: the last report stands until the
    // conflicts are resolved, rather than ranges nobody can compare.
    let mut observer = observer;
    assert_eq!(observer.rescan().unwrap(), before);

    repo.write("old", "resolved\n");
    repo.git(&["add", "old"]);
    repo.write(FILE, &ORIGINAL.replace("two", "TWO"));
    let (observer, edited) = next(observer);
    assert_eq!(edited.files["old"], Some(vec![lines(1, 2)]));
    assert_eq!(edited.files[FILE], Some(vec![lines(2, 3)]));
    assert!(edited.origins.is_empty());
    repo.git(&["add", FILE]);
    repo.git(&["-c", "core.editor=true", "rebase", "--continue"]);
    let (_, done) = next(observer);
    let context = done.git.unwrap();
    assert_eq!(context.branch.as_deref(), Some("topic"));
    assert_eq!(done.files, edited.files);
    assert_eq!(done.origins[FILE], context.head);
}

#[test]
fn switching_during_diff_never_publishes_files_under_the_previous_branch() {
    let repo = Repo::new();
    repo.remote("origin", "git@github.com:team/test.git", "main", &repo.base);
    repo.git(&["branch", "second"]);
    let mut observer = repo.observe();
    let before = observer.rescan().unwrap();
    // Both branches point at the same commit, so a SHA check alone misses it.
    during_diff(&repo, "switch second");
    let raced = observer.rescan();
    assert_eq!(repo.git(&["branch", "--show-current"]), "second");
    assert!(raced.is_err());
    assert_eq!(observer.scan.last.as_ref(), Some(&before));
    let (_, recovered) = next(observer);
    assert_eq!(recovered.git.unwrap().branch.as_deref(), Some("second"));
    assert_eq!(recovered.files["old"], Some(vec![lines(1, 2)]));
}

#[cfg(unix)]
#[test]
fn restoring_the_index_and_disk_during_diff_never_combines_two_states() {
    let repo = Repo::new();
    repo.git(&["switch", "-c", "replacement"]);
    repo.write(FILE, &ORIGINAL.replace("two", "TWO"));
    repo.git(&["commit", "-am", "replace the edit"]);
    repo.git(&["switch", "topic"]);
    let mut observer = repo.observe();
    let before = observer.rescan().unwrap();
    // Both the branch and commit stay fixed. Only the index replacement
    // reveals that the worktree and cached diffs straddle a restore.
    during_diff(
        &repo,
        "restore --source replacement --staged --worktree -- .",
    );
    let raced = observer.rescan();
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), FILE);
    assert!(raced.is_err());
    assert_eq!(observer.scan.last.as_ref(), Some(&before));
    let (_, after) = next(observer);
    assert_eq!(after.files, [(FILE.into(), Some(vec![lines(2, 3)]))].into());
}

#[cfg(unix)]
#[test]
fn live_rebase_during_diff_reports_only_the_new_base() {
    use super::live::receive;
    use crate::LiveObserver;

    let repo = Repo::new();
    fs::write(repo.main.join(FILE), format!("zero\n{ORIGINAL}")).unwrap();
    git(&repo.main, &["commit", "-am", "advance main"]);
    let base = git(&repo.main, &["rev-parse", "HEAD"]);
    during_diff(
        &repo,
        "-c user.name=Test -c user.email=test@example.test rebase --autostash main",
    );
    let mut observer = LiveObserver::new(&repo.linked, None, false).unwrap();
    let work = receive(&mut observer).unwrap();
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), base);
    assert_eq!(work.base, base);
    assert_eq!(work.files, [("old".into(), Some(vec![lines(1, 2)]))].into());
    assert!(observer.fingerprints().dirty("old"));
    assert!(
        observer
            .fingerprints()
            .get(&base, "old", lines(1, 2))
            .is_some()
    );
}

#[cfg(unix)]
#[test]
fn a_commit_during_diff_is_an_ordinary_change_not_a_gap() {
    use super::live::receive;
    use crate::LiveObserver;

    let repo = Repo::new();
    let mut observer = LiveObserver::new(&repo.linked, None, false).unwrap();
    assert!(receive(&mut observer).unwrap().files.is_empty());
    during_diff(
        &repo,
        "-c user.name=Test -c user.email=test@example.test commit -qam during",
    );
    let work = receive(&mut observer).unwrap();
    assert!(!observer.last_was_recovery());
    assert_eq!(work.origins["old"], repo.git(&["rev-parse", "HEAD"]));
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "during");
}

#[test]
fn a_replacement_worktree_at_the_same_path_cannot_inherit_the_watch() {
    let repo = Repo::new();
    repo.write("old", "active work\n");
    let mut observer = repo.observe();
    let before = observer.rescan().unwrap();
    let path = repo.linked.to_str().unwrap();
    let moved = repo.linked.with_file_name("moved");
    let moved = moved.to_str().unwrap();
    git(&repo.main, &["worktree", "move", path, moved]);
    git(&repo.main, &["worktree", "add", "-b", "replacement", path]);
    assert!(observer.rescan().is_err());
    assert_eq!(observer.scan.last.as_ref(), Some(&before));
    git(&repo.main, &["worktree", "remove", path]);
    git(&repo.main, &["worktree", "move", moved, path]);
    assert_eq!(observer.rescan().unwrap(), before);
}

#[cfg(unix)]
#[test]
fn recreating_the_same_branch_and_git_directory_needs_a_new_watch() {
    let repo = Repo::new();
    let path = repo.linked.to_str().unwrap();
    let dir = repo.git(&["rev-parse", "--absolute-git-dir"]);
    let mut observer = repo.observe();
    let before = observer.rescan().unwrap();
    git(&repo.main, &["worktree", "remove", path]);
    git(&repo.main, &["worktree", "add", path, "topic"]);
    assert_eq!(repo.git(&["rev-parse", "--absolute-git-dir"]), dir);
    repo.write("old", "new checkout\n");
    assert!(observer.rescan().is_err());
    assert_eq!(observer.scan.last.as_ref(), Some(&before));
    assert!(repo.observe().rescan().unwrap().files.contains_key("old"));
}
