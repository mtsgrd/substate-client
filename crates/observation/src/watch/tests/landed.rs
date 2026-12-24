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
    assert_eq!(
        (before.landed, after.landed.as_ref()),
        (None, Some(&landed))
    );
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
    assert_eq!(work.files[FILE], Some(vec![lines(3, 4)]));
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

#[test]
fn independent_edits_in_the_same_file_survive_a_rebase_without_stale_warnings() {
    let repo = Repo::new();
    let local = ORIGINAL.replace("six", "six changed");
    repo.write(FILE, &local);
    repo.write("old", "also landed\n");
    repo.git(&["commit", "-am", "both paths"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    fs::write(repo.main.join(FILE), format!("extra\n{ORIGINAL}")).unwrap();
    let published = land(&repo);
    let mut observer = repo.observe();
    assert!(observer.rescan().unwrap().files.is_empty());

    repo.write(FILE, ORIGINAL);
    repo.write("old", "old\n");
    let work = observer.rescan().unwrap();
    assert_eq!(work.files[FILE], Some(vec![lines(6, 7)]));
    // The upstream insertion shifts line numbers. Only the exact sibling
    // can safely share its published line coordinates.
    assert_eq!(work.bases[FILE], head);
    assert_eq!(work.bases["old"], published);
}

#[test]
fn a_conflicting_file_does_not_bring_back_its_landed_sibling() {
    let repo = Repo::new();
    repo.write(FILE, &ORIGINAL.replace("two", "topic"));
    repo.write("old", "published\n");
    repo.git(&["commit", "-am", "two files"]);
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "upstream")).unwrap();
    git(&repo.main, &["commit", "-am", "overlapping edit"]);
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "resolution")).unwrap();
    fs::write(repo.main.join("old"), "published\n").unwrap();
    git(&repo.main, &["commit", "-a", "-C", "topic"]);
    let mut observer = repo.observe();
    let work = observer.rescan().unwrap();
    assert_eq!(work.files.len(), 1);
    assert_eq!(work.files[FILE], Some(vec![lines(2, 3)]));
    assert_eq!(work.bases[FILE], repo.base);

    // Reverting the verified sibling to the fork is still new work.
    repo.write("old", "old\n");
    repo.git(&["add", "old"]);
    repo.write("old", "published\n");
    let work = observer.rescan().unwrap();
    assert_eq!(work.files.len(), 2);
    assert_eq!(work.bases["old"], repo.git(&["rev-parse", "main"]));
    assert!(!work.origins.contains_key("old"));
}

#[test]
fn an_edit_already_in_the_parent_does_not_prove_the_whole_patch_landed() {
    let repo = Repo::new();
    let shared = ORIGINAL.replace("two", "shared");
    let local = shared.replace("six", "topic");
    repo.write(FILE, &local);
    repo.git(&["commit", "-am", "both changes"]);
    fs::write(repo.main.join(FILE), shared).unwrap();
    git(&repo.main, &["commit", "-am", "independent first change"]);
    fs::write(repo.main.join(FILE), local).unwrap();
    git(&repo.main, &["commit", "-a", "-C", "topic"]);

    // A forward merge alone gives the same final bytes. Undoing the
    // topic would also undo the independently published first change.
    let work = repo.observe().rescan().unwrap();
    assert_eq!(work.files[FILE], Some(vec![lines(2, 3), lines(6, 7)]));
}

#[test]
fn a_branch_counts_as_pushed_only_while_the_remote_holds_it_as_it_stands() {
    let repo = Repo::new();
    let mut observer = repo.observe();
    // With no remote there is nothing to push to: edits count as they come.
    repo.write(FILE, "local\n");
    assert!(observer.rescan().unwrap().pushed);

    repo.remote("origin", "git@github.com:team/test.git", "main", &repo.base);
    let mut observer = repo.observe();
    repo.git(&["commit", "-qam", "work"]);
    assert!(!observer.rescan().unwrap().pushed);
    let head = repo.git(&["rev-parse", "HEAD"]);
    // Another branch at this commit says nothing of this one.
    repo.git(&["update-ref", "refs/remotes/origin/other", &head]);
    assert!(!observer.rescan().unwrap().pushed);
    // Pushed with or without `-u`, and under another name with it.
    repo.git(&["branch", "--set-upstream-to", "origin/other"]);
    assert!(observer.rescan().unwrap().pushed);
    repo.git(&["branch", "--unset-upstream"]);
    assert!(!observer.rescan().unwrap().pushed);
    repo.git(&["update-ref", "refs/remotes/origin/topic", &head]);
    let pushed = observer.rescan().unwrap();
    assert!(pushed.pushed);
    assert_eq!(pushed.branch.as_deref(), Some("topic"));

    // An edit after the push, or a commit the remote lacks, unpushes it.
    repo.write(FILE, "edited again\n");
    assert!(!observer.rescan().unwrap().pushed);
    repo.git(&["commit", "-qam", "more"]);
    assert!(!observer.rescan().unwrap().pushed);
}

#[test]
fn a_report_lists_the_branchs_commits_beyond_its_base() {
    let repo = Repo::new();
    let mut observer = repo.observe();
    repo.write(FILE, &ORIGINAL.replace("two", "first"));
    repo.git(&["commit", "-qam", "first"]);
    let first = repo.git(&["rev-parse", "HEAD"]);
    repo.write(FILE, &ORIGINAL.replace("two", "second"));
    repo.git(&["commit", "-qam", "second"]);
    let second = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(observer.rescan().unwrap().commits, [second, first]);
}
