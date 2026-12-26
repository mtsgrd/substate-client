use super::{Checkout, FILE, GITHUB, INSERTED, ORIGINAL, Repo, Watch, commits, edited, files};

// CI rebases a separate checkout. The watched branch keeps its original IDs.
fn land(repo: &Repo) -> String {
    repo.main.save("data", "\0unrelated");
    repo.main
        .git("switch -c ci topic\nrebase main\nswitch main\nmerge --ff-only ci");
    repo.main.head()
}

/// A checkout of a repository on GitHub, with nothing done in it yet.
fn on_github() -> Repo {
    let repo = Repo::new();
    repo.remote("origin", GITHUB, "main", "HEAD");
    repo
}

#[test]
fn fetching_a_rebased_landing_clears_work_without_moving_the_checkout() {
    let repo = on_github();
    let head = repo.save(FILE, "landed\n");
    let landed = land(&repo);
    let (mut watch, before) = repo.following();
    repo.fetched("origin/main", &landed);
    let after = watch.next();
    assert_eq!(
        (before.files, before.landed),
        (files([(FILE, "1-8")]), None)
    );
    assert_eq!(
        (after.files, after.git.unwrap().head, after.landed),
        (files([]), head, Some(landed))
    );
}

#[test]
fn a_landed_deletion_and_insertion_clear_and_stay_clear() {
    let repo = Repo::new();
    repo.git("rm old");
    repo.save(FILE, INSERTED);
    land(&repo);
    let (mut watch, work) = repo.watching();
    assert!(work.files.is_empty() && work.insertions.is_empty());
    assert!(work.origins.is_empty() && work.bases.is_empty());
    assert_eq!(watch.scan(), work);
}

#[test]
fn a_rewritten_comparison_branch_can_lose_the_landing() {
    let repo = Repo::new();
    repo.save(FILE, "landed\n");
    repo.remote("origin", GITHUB, "main", &land(&repo));
    let (mut watch, landed) = repo.following();
    repo.fetched("origin/main", &repo.base);
    let restored = watch.next();
    assert_eq!(
        (landed.files, restored.files),
        (files([]), files([(FILE, "1-8")]))
    );
}

/// Two commits landed, then more than a full window of unrelated ones on
/// main, with a watch from before those. Returns both as they landed.
fn landed_long_ago() -> (Repo, Watch, [String; 2]) {
    let repo = Repo::new();
    repo.save(FILE, INSERTED);
    repo.save("old", "also landed\n");
    let second = land(&repo);
    let (watch, _) = repo.watching();
    let mut tip = second.clone();
    for _ in 0..150 {
        tip = repo.git(&format!("commit-tree main^{{tree}} -p {tip} -m unrelated"));
    }
    let first = repo.git("rev-parse main^");
    repo.git(&format!("update-ref refs/heads/main {tip}"));
    (repo, watch, [first, second])
}

#[test]
fn a_busy_default_branch_does_not_bring_back_landed_work() {
    let (repo, mut watch, [first, _]) = landed_long_ago();
    let quiet = watch.scan();
    let local = repo.save(FILE, &INSERTED.replace("two", "2"));
    // A cold start: the first observer's cache must not be required.
    let work = repo.scan();
    assert_eq!(
        (quiet.files, work.files),
        (files([]), files([(FILE, "3-4")]))
    );
    assert_eq!(work.bases, commits([(FILE, &first)]));
    assert_eq!(work.origins, commits([(FILE, &local)]));
}

#[test]
fn reverting_landed_work_is_new_work_even_if_only_staged() {
    let (repo, mut watch, [_, second]) = landed_long_ago();
    repo.stage("old", "old\n");
    repo.write("old", "also landed\n");
    let staged = watch.scan();
    repo.git("restore --staged old");
    repo.write("old", "old\n");
    assert_eq!(
        (staged.bases, staged.origins),
        (commits([("old", &second)]), commits([]))
    );
    assert_eq!(watch.scan().files, staged.files);
}

#[test]
fn a_matching_message_and_an_inexact_patch_do_not_hide_work() {
    let repo = Repo::new();
    repo.save(FILE, "keep spaces\n");
    land(&repo);
    repo.main.write(FILE, "keepspaces\n");
    repo.main.git("commit -a --amend --no-edit");
    let work = repo.scan();
    assert_eq!(work.base, repo.base);
    assert!(work.files.contains_key(FILE));
}

#[test]
fn an_independent_change_with_identical_content_is_not_a_landing() {
    let repo = Repo::new();
    repo.save(FILE, "same\n");
    repo.main.save(FILE, "same\n");
    assert!(repo.scan().files.contains_key(FILE));
}

#[test]
fn two_matching_starts_leave_the_branch_visible() {
    let repo = Repo::new();
    repo.save(FILE, "local\n");
    land(&repo);
    repo.main.git("revert --no-edit HEAD\ncherry-pick topic");
    let work = repo.scan();
    assert_eq!(work.base, repo.base);
    assert!(work.files.contains_key(FILE));
}

/// Two files changed in one commit, which landed on top of main's own edit
/// above the lines changed in one. Returns the commit and it as landed.
fn landed_on_an_edit() -> (Repo, String, String) {
    let repo = Repo::new();
    repo.write(FILE, &edited(&[("six", "six changed")]));
    let head = repo.save("old", "also landed\n");
    repo.main.save(FILE, &format!("extra\n{ORIGINAL}"));
    let published = land(&repo);
    (repo, head, published)
}

#[test]
fn independent_edits_in_the_same_file_survive_a_rebase_without_stale_warnings() {
    let (repo, _, _) = landed_on_an_edit();
    assert_eq!(repo.scan().files, files([]));
}

#[test]
fn undoing_a_landing_shares_mains_coordinates_only_where_the_file_is_as_published() {
    let (repo, head, published) = landed_on_an_edit();
    let (mut watch, _) = repo.watching();
    repo.write(FILE, ORIGINAL);
    repo.write("old", "old\n");
    let work = watch.scan();
    assert_eq!(work.files, files([(FILE, "6-7"), ("old", "1-2")]));
    // The upstream insertion shifts line numbers. Only the exact sibling
    // can safely share its published line coordinates.
    assert_eq!(work.bases, commits([(FILE, &head), ("old", &published)]));
}

/// Two files changed in one commit, of which CI landed one as it was and the
/// other as it resolved a conflict there.
fn landed_with_a_conflict() -> Repo {
    let repo = Repo::new();
    repo.write(FILE, &edited(&[("two", "topic")]));
    repo.save("old", "published\n");
    repo.main.save(FILE, &edited(&[("two", "upstream")]));
    repo.main.write(FILE, &edited(&[("two", "resolution")]));
    repo.main.write("old", "published\n");
    repo.main.git("commit -a -C topic");
    repo
}

#[test]
fn a_conflicting_file_does_not_bring_back_its_landed_sibling() {
    let repo = landed_with_a_conflict();
    let work = repo.scan();
    assert_eq!(work.files, files([(FILE, "2-3")]));
    assert_eq!(work.bases, commits([(FILE, &repo.base)]));
}

#[test]
fn reverting_a_landed_sibling_of_a_conflict_is_still_new_work() {
    let repo = landed_with_a_conflict();
    let (mut watch, _) = repo.watching();
    repo.stage("old", "old\n");
    repo.write("old", "published\n");
    let work = watch.scan();
    assert_eq!(
        work.bases,
        commits([(FILE, &repo.base), ("old", &repo.main.head())])
    );
    assert!(work.files.len() == 2 && !work.origins.contains_key("old"));
}

#[test]
fn an_edit_already_in_the_parent_does_not_prove_the_whole_patch_landed() {
    let repo = Repo::new();
    let both = edited(&[("two", "shared"), ("six", "topic")]);
    repo.save(FILE, &both);
    repo.main.save(FILE, &edited(&[("two", "shared")]));
    repo.main.write(FILE, &both);
    repo.main.git("commit -a -C topic");
    // A forward merge alone gives the same final bytes. Undoing the
    // topic would also undo the independently published first change.
    assert_eq!(repo.scan().files, files([(FILE, "2-3 6-7")]));
}

#[test]
fn edits_count_as_pushed_where_there_is_no_remote() {
    let repo = Repo::new();
    repo.write(FILE, "local\n");
    assert!(repo.scan().pushed);
}

#[test]
fn a_branch_counts_as_pushed_once_the_remote_holds_it() {
    let repo = on_github();
    let mut watch = repo.watch();
    repo.save(FILE, "local\n");
    // Each builds on the one before.
    for (command, pushed) in [
        ("version", false),
        // Another branch at this commit says nothing of this one.
        ("update-ref refs/remotes/origin/other HEAD", false),
        // Pushed with or without `-u`, and under another name with it.
        ("branch --set-upstream-to origin/other", true),
        ("branch --unset-upstream", false),
        ("update-ref refs/remotes/origin/topic HEAD", true),
    ] {
        repo.git(command);
        let work = watch.scan();
        assert_eq!(
            (work.pushed, work.branch.as_deref()),
            (pushed, Some("topic")),
            "{command}"
        );
    }
}

#[test]
fn an_edit_or_a_commit_after_the_push_unpushes_a_branch() {
    let repo = on_github();
    repo.save(FILE, "local\n");
    repo.fetched("origin/topic", "HEAD");
    let (mut watch, pushed) = repo.watching();
    repo.write(FILE, "edited again\n");
    let edited = watch.scan();
    repo.commit("more");
    assert_eq!(
        [pushed.pushed, edited.pushed, watch.scan().pushed],
        [true, false, false]
    );
}

#[test]
fn a_report_lists_the_branchs_commits_beyond_its_base() {
    let repo = Repo::new();
    let first = repo.save(FILE, "first\n");
    let second = repo.save(FILE, "second\n");
    assert_eq!(repo.scan().commits, [second, first]);
}
