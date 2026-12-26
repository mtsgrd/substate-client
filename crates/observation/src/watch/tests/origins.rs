use super::{Checkout, FILE, Repo, commits, edited, files, git};

#[test]
fn linked_worktrees_keep_shared_origins_after_unrelated_commits() {
    let (repo, new) = (Repo::new(), "src/[new]* β");
    let shared = repo.save(new, "shared file\n");
    let sibling = repo.worktree("sibling");
    let left = repo.save("old", "left only\n");
    let right = sibling.save("data", "\0other");
    assert_eq!(
        repo.scan().origins,
        commits([(new, &shared), ("old", &left)])
    );
    assert_eq!(
        sibling.scan().origins,
        commits([(new, &shared), ("data", &right)])
    );
}

/// Two files changed by the one commit returned.
fn committed() -> (Repo, String) {
    let repo = Repo::new();
    repo.write(FILE, "committed\n");
    let id = repo.save("old", "also committed\n");
    (repo, id)
}

#[test]
fn edits_on_disk_and_untracked_paths_have_no_commit_evidence() {
    let (repo, id) = committed();
    let mut watch = repo.watch().untracked();
    watch.scan();
    repo.write(FILE, "on disk\n");
    repo.write("untracked", "new\n");
    let dirty = watch.scan();
    assert_eq!(dirty.origins, commits([("old", &id)]));
    assert!(dirty.files.contains_key("untracked"));
}

#[test]
fn a_staged_edit_hides_the_commit_until_it_is_unstaged() {
    let (repo, id) = committed();
    repo.stage(FILE, "staged\n");
    repo.write(FILE, "committed\n");
    let (mut watch, staged) = repo.watching();
    repo.git("restore --staged src");
    assert_eq!(staged.origins, commits([("old", &id)]));
    assert_eq!(watch.scan().origins, commits([(FILE, &id), ("old", &id)]));
}

#[test]
fn a_mode_only_edit_to_the_index_has_no_commit_evidence() {
    let (repo, id) = committed();
    // The blob ID stays the same.
    repo.git("update-index --chmod=+x old");
    assert_eq!(repo.scan().origins, commits([(FILE, &id)]));
}

#[test]
fn an_edit_hidden_from_an_ordinary_diff_has_no_commit_evidence() {
    let (repo, id) = committed();
    repo.git("update-index --assume-unchanged old");
    repo.write("old", "invisible to ordinary diff\n");
    assert_eq!(repo.scan().origins, commits([(FILE, &id)]));
}

#[test]
fn a_deletion_has_its_commit_until_the_file_is_back_on_disk() {
    let repo = Repo::new();
    repo.git("rm old");
    let deleted = repo.commit("remove old");
    let (mut watch, gone) = repo.watching();
    repo.write("old", "untracked replacement\n");
    let origins = (gone.origins, watch.scan().origins);
    assert_eq!(origins, (commits([("old", &deleted)]), commits([])));
}

#[test]
fn a_deleted_file_back_in_the_index_alone_has_no_commit() {
    let repo = Repo::new();
    repo.git("rm old");
    repo.commit("remove old");
    repo.stage("old", "replacement\n");
    repo.delete("old");
    assert_eq!(repo.scan().origins, commits([]));
}

/// Files and folders that took each other's paths in one commit, merged
/// into a branch with a commit of its own. Returns both commits.
fn reorganised() -> (Repo, String, String) {
    let repo = Repo::new();
    repo.git("rm -r old src");
    repo.stage("old/module", "split module\n");
    let shared = repo.save("src", "collapsed module\n");
    let unrelated = repo.side("integration", "data", "\0other");
    repo.git("merge --no-edit topic");
    (repo, shared, unrelated)
}

#[test]
fn shared_file_directory_swaps_keep_the_deleted_paths_through_a_merge() {
    let (repo, shared, unrelated) = reorganised();
    let swapped = ["old", "old/module", FILE, "src"];
    let expected = commits(swapped.map(|path| (path, &*shared)));
    let mut origins = repo.scan().origins;
    assert_eq!(origins.remove("data"), Some(unrelated));
    assert_eq!(origins, expected);
}

#[test]
fn a_file_restored_where_a_directory_took_its_place_is_a_new_edit() {
    let (repo, shared, _) = reorganised();
    let mut watch = repo.watch();
    watch.scan();
    repo.git("restore --source main --staged --worktree -- old");
    repo.write("old", "independent\n");
    let edited = watch.scan();
    assert!(edited.files.contains_key("old") && !edited.origins.contains_key("old"));
    assert_eq!(edited.origins[FILE], shared);
}

/// A commit and its cherry-pick onto another branch, which is checked out.
fn picked(how: &str) -> (Repo, String, String) {
    let repo = Repo::new();
    let original = repo.save(FILE, "shared bytes\n");
    repo.side("picked", "old", "different parent\n");
    repo.git(&format!("{how} {original}"));
    let copy = repo.head();
    (repo, original, copy)
}

#[test]
fn ordinary_cherry_pick_keeps_its_id_and_verifies_its_source() {
    let (repo, original, copy) = picked("cherry-pick");
    let work = repo.scan();
    assert_ne!(original, copy);
    assert_eq!(work.origins[FILE], copy);
    assert_eq!(work.cherry_picks, commits([(&copy, &original)]));
}

#[test]
fn the_same_bytes_on_the_original_branch_have_the_original_commit() {
    let (repo, original, _) = picked("cherry-pick");
    let (mut watch, copied) = repo.watching();
    repo.git("switch topic\ncommit --allow-empty -m inherited");
    let inherited = watch.scan();
    assert_eq!(inherited.files[FILE], copied.files[FILE]);
    assert_eq!(inherited.origins, commits([(FILE, &original)]));
}

#[test]
fn an_edit_put_back_has_its_commit_again() {
    let repo = Repo::new();
    let id = repo.save(FILE, "shared bytes\n");
    let mut watch = repo.watch();
    let [edited, back] = ["independent edit\n", "shared bytes\n"].map(|text| {
        repo.write(FILE, text);
        watch.scan().origins
    });
    assert_eq!((edited, back), (commits([]), commits([(FILE, &id)])));
}

#[cfg(unix)]
#[test]
fn untracked_replacements_do_not_prove_a_committed_file_directory_swap() {
    let repo = Repo::new();
    repo.git("rm -r old src");
    let deleted = repo.save("older", "similar name\n");
    repo.write("old/untracked", "new module\n");
    std::os::unix::fs::symlink("missing", repo.linked.join("src")).unwrap();
    let work = repo.scan();
    assert_eq!(work.origins, commits([("older", &deleted)]));
    assert_eq!(
        work.files,
        files([(FILE, "1-8"), ("old", "1-2"), ("older", "?")])
    );
}

/// Both sides of a merge, after a commit they share. Returns the shared one,
/// topic's and the other side's.
fn joined() -> (Repo, [String; 3]) {
    let repo = Repo::new();
    let common = repo.save("data", "\0common");
    repo.git("branch side");
    let left = repo.save(FILE, "left\n");
    repo.git("switch side");
    let right = repo.save("old", "right\n");
    repo.join("side");
    (repo, [common, left, right])
}

#[test]
fn a_real_merge_inherits_both_sides_and_their_shared_ancestor() {
    let (repo, [common, left, right]) = joined();
    let expected = commits([("data", &common), (FILE, &left), ("old", &right)]);
    assert_eq!(repo.scan().origins, expected);
}

#[test]
fn a_commit_after_a_merge_takes_over_only_its_own_path() {
    let (repo, [common, _, right]) = joined();
    let (mut watch, _) = repo.watching();
    let later = repo.save(FILE, "later\n");
    let expected = commits([("data", &common), (FILE, &later), ("old", &right)]);
    assert_eq!(watch.scan().origins, expected);
}

#[test]
fn three_way_integration_keeps_each_topic_commit() {
    let repo = Repo::new();
    let topic = repo.save(FILE, "local\n");
    let one = repo.side("one", "old", "first side\n");
    let two = repo.side("two", "data", "\0second side");
    repo.join("one two");
    let expected = commits([(FILE, &topic), ("old", &one), ("data", &two)]);
    assert_eq!(repo.scan().origins, expected);
}

#[test]
fn matching_merge_parents_with_independent_writes_are_ambiguous() {
    let repo = Repo::new();
    repo.write(FILE, "identical\n");
    let left = repo.save("old", "left only\n");
    repo.side("side", FILE, "identical\n");
    repo.join("side");
    // The entire merge tree matches the first parent. The second parent
    // has the same FILE contents but acquired them independently.
    let work = repo.scan();
    assert!(work.files.contains_key(FILE));
    assert_eq!(work.origins, commits([("old", &left)]));
}

#[test]
fn a_new_merge_result_belongs_to_neither_parent() {
    let repo = Repo::new();
    repo.save(FILE, &edited(&[("one", "ONE")]));
    repo.side("side", FILE, &edited(&[("seven", "SEVEN")]));
    let merged = repo.join("side");
    assert_eq!(repo.scan().origins, commits([(FILE, &merged)]));
}

#[test]
fn identical_bytes_in_distinct_commits_have_distinct_origins() {
    let repo = Repo::new();
    let first = repo.save("old", "same\n");
    let (mut watch, before) = repo.watching();
    repo.save("old", "second\n");
    let last = repo.save("old", "same\n");
    repo.git("commit --allow-empty -m unrelated");
    assert_eq!(before.origins, commits([("old", &first)]));
    assert_eq!(watch.scan().origins, commits([("old", &last)]));
}

#[test]
fn committing_existing_ranges_wakes_a_local_observer_for_origins_alone() {
    let repo = Repo::new();
    repo.write("old", "edit\n");
    let (mut watch, dirty) = repo.watching();
    let committed = repo.commit("commit edit");
    let clean = watch.next();
    assert_eq!(
        (dirty.base, dirty.git, dirty.files),
        (clean.base, clean.git, clean.files)
    );
    assert_eq!(
        (dirty.origins, clean.origins),
        (commits([]), commits([("old", &committed)]))
    );
    assert_ne!(dirty.report, clean.report);
}

#[test]
fn editing_committed_lines_again_wakes_for_the_lost_origin_alone() {
    let repo = Repo::new();
    repo.save("old", "edit\n");
    let (mut watch, clean) = repo.watching();
    repo.write("old", "another edit on the same line\n");
    let again = watch.next();
    assert_eq!((again.files, again.origins), (clean.files, commits([])));
    assert_ne!(again.report, clean.report);
}

/// Whether FILE's edit has a commit, and whether it is known to have none.
fn evidence(repo: &Repo) -> (bool, bool) {
    let mut seen = crate::Fingerprints::default();
    let mut watch = repo.watch();
    let (work, _) = watch
        .observer()
        .scan
        .next(Some(&mut seen))
        .unwrap()
        .unwrap();
    assert!(work.files.contains_key(FILE));
    (work.origins.contains_key(FILE), seen.dirty(FILE))
}

#[test]
fn a_path_is_known_to_be_dirty_until_it_is_committed() {
    let repo = Repo::new();
    repo.write(FILE, "first\n");
    let before = evidence(&repo);
    repo.commit("one");
    assert_eq!((before, evidence(&repo)), ((false, true), (true, false)));
}

#[test]
fn an_edit_over_an_older_commit_is_known_to_be_dirty() {
    let repo = Repo::new();
    repo.save(FILE, "first\n");
    repo.save("old", "another path\n");
    repo.write(FILE, "second\n");
    assert_eq!(evidence(&repo), (false, true));
}

#[test]
fn a_history_that_names_two_commits_is_unresolved_and_not_dirty() {
    let repo = Repo::new();
    repo.save(FILE, "first\n");
    repo.side("side", FILE, "first\n");
    repo.join("side");
    assert_eq!(evidence(&repo), (false, false));
}

#[test]
fn a_trailer_names_the_source_only_while_the_worktree_is_clean() {
    let (repo, original, copy) = picked("cherry-pick -x");
    let (mut watch, clean) = repo.watching();
    repo.write(FILE, "edited again\n");
    assert_eq!(clean.cherry_picks, commits([(&copy, &original)]));
    assert_eq!(watch.scan().cherry_picks, commits([]));
}

#[test]
fn a_trailer_on_another_change_proves_nothing() {
    let (repo, original, _) = picked("cherry-pick -x");
    repo.write(FILE, "edited again\n");
    repo.commit(&format!("fake\n\n(cherry picked from commit {original})"));
    assert_eq!(repo.scan().cherry_picks, commits([]));
}

#[test]
fn an_expired_reflog_does_not_turn_matching_commits_into_proof() {
    let (repo, _, copy) = picked("cherry-pick");
    git(&repo.linked, &["reflog", "delete", "HEAD@{0}"]);
    let work = repo.scan();
    assert_eq!(work.origins[FILE], copy);
    assert_eq!(work.cherry_picks, commits([]));
}
