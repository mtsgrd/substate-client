use super::{FILE, GitObserver, ORIGINAL, Repo, git, lines, next};
use std::fs;

// CI rebases a separate checkout. The watched branch keeps its original IDs.
fn land(repo: &Repo) -> String {
    fs::write(repo.main.join("data"), b"\0unrelated").unwrap();
    git(&repo.main, &["commit", "-am", "another landing"]);
    git(&repo.main, &["switch", "-c", "ci", "topic"]);
    git(&repo.main, &["rebase", "main"]);
    git(&repo.main, &["switch", "main"]);
    git(&repo.main, &["merge", "--ff-only", "ci"]);
    git(&repo.main, &["rev-parse", "HEAD"])
}

#[test]
fn fetching_a_rebased_landing_clears_work_without_moving_the_checkout() {
    let repo = Repo::new();
    repo.remote("origin", "git@github.com:team/test.git", "main", &repo.base);
    repo.write(FILE, "landed\n");
    repo.git(&["rm", "old"]);
    repo.git(&["commit", "-am", "change and delete"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let landed = land(&repo);
    assert_ne!(head, landed);
    let (observer, before) = next(GitObserver::from_remote_default(&repo.linked).unwrap());
    assert_eq!(before.files.len(), 2);

    let remote = "refs/remotes/origin/main";
    repo.git(&["update-ref", remote, &landed]);
    let (mut observer, after) = next(observer);
    assert!(after.files.is_empty());
    assert!(after.origins.is_empty() && after.bases.is_empty() && after.insertions.is_empty());
    assert_eq!(after.git.as_ref().unwrap().head, head);
    assert_eq!(observer.rescan().unwrap(), after);

    // A rewritten comparison branch can lose the landing.
    repo.git(&["update-ref", remote, &repo.base]);
    let (_, restored) = next(observer);
    assert_eq!(restored.files, before.files);
}

#[test]
fn a_busy_default_branch_does_not_bring_back_landed_work() {
    let repo = Repo::new();
    repo.write(FILE, &format!("inserted\n{ORIGINAL}"));
    repo.git(&["commit", "-am", "insert a line"]);
    repo.write("old", "also landed\n");
    repo.git(&["commit", "-am", "second change"]);
    let landed = land(&repo);
    let first = repo.git(&["rev-parse", "main^"]);
    let mut observer = repo.observe();
    assert!(observer.rescan().unwrap().files.is_empty());

    // Let more than a full window of unrelated commits pass. Also check a
    // cold start below: the first observer's cache must not be required.
    let mut tip = landed.clone();
    for _ in 0..150 {
        tip = repo.git(&["commit-tree", "main^{tree}", "-p", &tip, "-m", "unrelated"]);
    }
    repo.git(&["update-ref", "refs/heads/main", &tip]);
    assert!(observer.rescan().unwrap().files.is_empty());
    repo.write(FILE, &format!("inserted\n{}", ORIGINAL.replace("two", "2")));
    repo.git(&["commit", "-am", "still local"]);
    let local = repo.git(&["rev-parse", "HEAD"]);
    let mut observer = repo.observe();
    let work = observer.rescan().unwrap();
    assert_eq!(work.files.len(), 1);
    assert_eq!(work.files[FILE], Some(vec![lines(3, 3)]));
    assert_eq!(work.bases[FILE], first);
    assert_eq!(work.origins[FILE], local);

    // Reverting to the original fork is itself new work, even if only staged.
    repo.write("old", "old\n");
    repo.git(&["add", "old"]);
    repo.write("old", "also landed\n");
    let staged = observer.rescan().unwrap();
    assert_eq!(staged.bases["old"], landed);
    assert!(!staged.origins.contains_key("old"));
    repo.git(&["restore", "--staged", "old"]);
    repo.write("old", "old\n");
    assert_eq!(observer.rescan().unwrap().files, staged.files);
}

#[test]
fn a_matching_message_and_an_inexact_patch_do_not_hide_work() {
    let repo = Repo::new();
    repo.write(FILE, "keep spaces\n");
    repo.git(&["commit", "-am", "one change"]);
    land(&repo);
    fs::write(repo.main.join(FILE), "keepspaces\n").unwrap();
    git(&repo.main, &["commit", "-a", "--amend", "--no-edit"]);
    let work = repo.observe().rescan().unwrap();
    assert_eq!(work.base, repo.base);
    assert!(work.files.contains_key(FILE));
}

#[test]
fn an_independent_change_with_identical_content_is_not_a_landing() {
    let repo = Repo::new();
    repo.write(FILE, "same\n");
    repo.git(&["commit", "-am", "local"]);
    fs::write(repo.main.join(FILE), "same\n").unwrap();
    git(&repo.main, &["commit", "-am", "independent"]);
    assert!(repo.observe().rescan().unwrap().files.contains_key(FILE));
}

#[test]
fn two_matching_starts_leave_the_branch_visible() {
    let repo = Repo::new();
    repo.write(FILE, "local\n");
    repo.git(&["commit", "-am", "change"]);
    land(&repo);
    git(&repo.main, &["revert", "--no-edit", "HEAD"]);
    git(&repo.main, &["cherry-pick", "topic"]);
    let work = repo.observe().rescan().unwrap();
    assert_eq!(work.base, repo.base);
    assert!(work.files.contains_key(FILE));
}
