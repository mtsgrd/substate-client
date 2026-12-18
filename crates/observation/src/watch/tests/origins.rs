use super::{FILE, GitObserver, Repo, git, next};
use std::fs;

fn commit(repo: &Repo, message: &str) -> String {
    repo.git(&["commit", "-am", message]);
    repo.git(&["rev-parse", "HEAD"])
}

#[test]
fn linked_worktrees_keep_shared_origins_after_unrelated_commits() {
    let repo = Repo::new();
    let new = "src/[new]* β";
    repo.write(FILE, "shared edit\n");
    repo.write(new, "shared file\n");
    repo.git(&["add", new]);
    let shared = commit(&repo, "shared");
    let sibling = repo.linked.with_file_name("sibling");
    repo.git(&[
        "worktree",
        "add",
        "-b",
        "sibling",
        sibling.to_str().unwrap(),
    ]);

    repo.write("old", "left only\n");
    let left = commit(&repo, "left");
    fs::write(sibling.join("data"), b"\0other").unwrap();
    git(&sibling, &["commit", "-am", "right"]);
    let right = git(&sibling, &["rev-parse", "HEAD"]);

    let a = repo.observe().rescan().unwrap();
    let b = GitObserver::new(&sibling, "main")
        .unwrap()
        .rescan()
        .unwrap();
    for path in [FILE, new] {
        assert_eq!(a.origins[path], shared);
        assert_eq!(b.origins[path], shared);
    }
    assert_eq!(a.origins["old"], left);
    assert_eq!(b.origins["data"], right);
    assert_ne!(left, right);
}

#[test]
fn dirty_index_disk_and_untracked_paths_have_no_commit_evidence() {
    let repo = Repo::new();
    repo.write(FILE, "committed\n");
    repo.write("old", "also committed\n");
    let id = commit(&repo, "branch");
    let mut observer = repo.observe().include_untracked(true);
    assert_eq!(observer.rescan().unwrap().origins.len(), 2);

    repo.write(FILE, "on disk\n");
    repo.write("untracked", "new\n");
    let dirty = observer.rescan().unwrap();
    assert!(dirty.files.contains_key("untracked"));
    assert_eq!(dirty.origins, [("old".into(), id.clone())].into());

    repo.git(&["add", FILE, "untracked"]);
    repo.write(FILE, "committed\n");
    let staged = observer.rescan().unwrap();
    assert_eq!(staged.origins, dirty.origins);
    repo.git(&["restore", "--staged", "--", FILE]);
    assert_eq!(observer.rescan().unwrap().origins[FILE], id);

    // A mode-only edit changes the index while retaining the blob ID.
    repo.git(&["update-index", "--chmod=+x", FILE]);
    assert!(!observer.rescan().unwrap().origins.contains_key(FILE));
    repo.git(&["update-index", "--assume-unchanged", "old"]);
    repo.write("old", "invisible to ordinary diff\n");
    assert!(!observer.rescan().unwrap().origins.contains_key("old"));
}

#[test]
fn deletion_requires_absence_in_the_index_and_on_disk() {
    let repo = Repo::new();
    repo.git(&["rm", "old"]);
    let deleted = commit(&repo, "remove old");
    let mut observer = repo.observe();
    assert_eq!(observer.rescan().unwrap().origins["old"], deleted);
    repo.write("old", "untracked replacement\n");
    assert!(observer.rescan().unwrap().origins.is_empty());
    repo.git(&["add", "old"]);
    fs::remove_file(repo.linked.join("old")).unwrap();
    assert!(observer.rescan().unwrap().origins.is_empty());
}

#[test]
fn shared_file_directory_swaps_keep_the_deleted_paths_through_a_merge() {
    let repo = Repo::new();
    repo.git(&["rm", "old", FILE]);
    fs::create_dir(repo.linked.join("old")).unwrap();
    repo.write("old/module", "split module\n");
    repo.write("src", "collapsed module\n");
    repo.git(&["add", "old", "src"]);
    let shared = commit(&repo, "reorganise modules");

    repo.git(&["switch", "-c", "integration", "main"]);
    repo.write("data", "\0other");
    commit(&repo, "unrelated");
    repo.git(&["merge", "--no-edit", "topic"]);
    let mut observer = GitObserver::new(&repo.linked, "main").unwrap();
    let merged = observer.rescan().unwrap();
    for path in ["old", "old/module", FILE, "src"] {
        assert_eq!(merged.origins.get(path), Some(&shared), "{path}");
    }

    // A real file restored at the old location is a new local edit.
    repo.git(&[
        "restore",
        "--source",
        "main",
        "--staged",
        "--worktree",
        "--",
        "old",
    ]);
    repo.write("old", "independent\n");
    let edited = observer.rescan().unwrap();
    assert!(edited.files.contains_key("old"));
    assert!(!edited.origins.contains_key("old"));
    assert_eq!(edited.origins[FILE], shared);
}

#[test]
fn ordinary_cherry_pick_keeps_its_id_and_verifies_its_source() {
    let repo = Repo::new();
    repo.write(FILE, "shared bytes\n");
    let original = commit(&repo, "change the file");
    repo.git(&["switch", "-c", "picked", "main"]);
    repo.write("old", "different parent\n");
    commit(&repo, "unrelated");
    repo.git(&["cherry-pick", &original]);
    let picked = repo.git(&["rev-parse", "HEAD"]);
    let mut observer = repo.observe();
    let independent = observer.rescan().unwrap();
    assert_ne!(original, picked);
    assert_eq!(independent.origins[FILE], picked);
    assert_eq!(independent.cherry_picks[&picked], original);

    repo.git(&["switch", "topic"]);
    repo.git(&["commit", "--allow-empty", "-m", "inherited"]);
    let inherited = observer.rescan().unwrap();
    assert_eq!(inherited.files[FILE], independent.files[FILE]);
    assert_eq!(inherited.origins[FILE], original);
    repo.write(FILE, "independent edit\n");
    assert!(!observer.rescan().unwrap().origins.contains_key(FILE));
    repo.write(FILE, "shared bytes\n");
    assert_eq!(observer.rescan().unwrap().origins[FILE], original);
}

#[cfg(unix)]
#[test]
fn untracked_replacements_do_not_prove_a_committed_file_directory_swap() {
    let repo = Repo::new();
    repo.git(&["rm", "old", FILE]);
    repo.write("older", "similar name\n");
    repo.git(&["add", "older"]);
    let deleted = commit(&repo, "remove files");
    let mut observer = GitObserver::new(&repo.linked, "main").unwrap();
    assert_eq!(observer.rescan().unwrap().origins[FILE], deleted);

    fs::create_dir(repo.linked.join("old")).unwrap();
    repo.write("old/untracked", "new module\n");
    std::os::unix::fs::symlink("missing", repo.linked.join("src")).unwrap();
    let work = observer.rescan().unwrap();
    assert_eq!(work.origins, [("older".into(), deleted)].into());
    assert!(work.files.contains_key(FILE));
    assert!(work.files.contains_key("old"));
}

#[test]
fn a_real_merge_inherits_both_sides_and_their_shared_ancestor() {
    let repo = Repo::new();
    repo.write("data", "\0common");
    let common = commit(&repo, "shared");
    repo.git(&["branch", "side"]);
    repo.write(FILE, "left\n");
    let left = commit(&repo, "left");
    repo.git(&["switch", "side"]);
    repo.write("old", "right\n");
    let right = commit(&repo, "right");
    repo.git(&["switch", "topic"]);
    repo.git(&["merge", "--no-ff", "-m", "join", "side"]);

    let mut observer = repo.observe();
    let merged = observer.rescan().unwrap();
    assert_eq!(merged.origins[FILE], left);
    assert_eq!(merged.origins["old"], right);
    assert_eq!(merged.origins["data"], common);

    repo.write(FILE, "later\n");
    let later = commit(&repo, "after merge");
    let after = observer.rescan().unwrap();
    assert_eq!(after.origins[FILE], later);
    assert_eq!(after.origins["old"], right);
}

#[test]
fn three_way_integration_keeps_each_topic_commit() {
    let repo = Repo::new();
    repo.write(FILE, "local\n");
    let topic = commit(&repo, "topic");
    repo.git(&["switch", "-c", "one", "main"]);
    repo.write("old", "first side\n");
    let one = commit(&repo, "first");
    repo.git(&["switch", "-c", "two", "main"]);
    repo.write("data", "\0second side");
    let two = commit(&repo, "second");
    repo.git(&["switch", "topic"]);
    repo.git(&["merge", "--no-ff", "-m", "integrate", "one", "two"]);

    let work = repo.observe().rescan().unwrap();
    assert_eq!(work.origins[FILE], topic);
    assert_eq!(work.origins["old"], one);
    assert_eq!(work.origins["data"], two);
}

#[test]
fn matching_merge_parents_with_independent_writes_are_ambiguous() {
    let repo = Repo::new();
    repo.write(FILE, "identical\n");
    repo.write("old", "left only\n");
    let left = commit(&repo, "left");
    repo.git(&["switch", "-c", "side", "main"]);
    repo.write(FILE, "identical\n");
    let right = commit(&repo, "right");
    repo.git(&["switch", "topic"]);
    repo.git(&["merge", "--no-ff", "-m", "join", "side"]);

    // The entire merge tree matches the first parent. The second parent
    // has the same FILE contents but acquired them independently.
    assert_ne!(left, right);
    let work = repo.observe().rescan().unwrap();
    assert!(work.files.contains_key(FILE));
    assert_eq!(work.origins, [("old".into(), left)].into());
}

#[test]
fn a_new_merge_result_belongs_to_neither_parent() {
    let repo = Repo::new();
    repo.write(FILE, "ONE\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    commit(&repo, "first line");
    repo.git(&["switch", "-c", "side", "main"]);
    repo.write(FILE, "one\ntwo\nthree\nfour\nfive\nsix\nSEVEN\n");
    commit(&repo, "last line");
    repo.git(&["switch", "topic"]);
    repo.git(&["merge", "--no-ff", "-m", "join", "side"]);
    let merged = repo.git(&["rev-parse", "HEAD"]);
    assert_eq!(repo.observe().rescan().unwrap().origins[FILE], merged);
}

#[test]
fn identical_bytes_in_distinct_commits_have_distinct_origins() {
    let repo = Repo::new();
    repo.write("old", "same\n");
    let first = commit(&repo, "first");
    let mut observer = repo.observe();
    assert_eq!(observer.rescan().unwrap().origins["old"], first);
    repo.write("old", "second\n");
    commit(&repo, "second");
    repo.write("old", "same\n");
    let last = commit(&repo, "same bytes again");
    repo.git(&["commit", "--allow-empty", "-m", "unrelated"]);
    assert_ne!(last, first);
    assert_eq!(observer.rescan().unwrap().origins["old"], last);
}

#[test]
fn committing_existing_ranges_wakes_a_local_observer_for_origins_alone() {
    let repo = Repo::new();
    repo.write("old", "edit\n");
    let (observer, dirty) = next(repo.observe());
    assert!(dirty.origins.is_empty());
    let committed = commit(&repo, "commit edit");
    let (observer, clean) = next(observer);
    assert_eq!(dirty.base, clean.base);
    assert_eq!(dirty.git, clean.git);
    assert_eq!(dirty.files, clean.files);
    assert_ne!(dirty.report, clean.report);
    assert_eq!(clean.origins["old"], committed);

    repo.write("old", "another edit on the same line\n");
    let (_, again) = next(observer);
    assert_eq!(again.files, clean.files);
    assert!(again.origins.is_empty());
    assert_ne!(again.report, clean.report);
}

#[test]
fn dirty_paths_are_told_from_an_unresolved_history() {
    let repo = Repo::new();
    repo.write(FILE, "first\n");
    let scan = |repo: &Repo| {
        let mut observer = repo.observe();
        let mut seen = crate::Fingerprints::default();
        let (work, _) = observer.scan.next(Some(&mut seen)).unwrap().unwrap();
        assert!(work.files.contains_key(FILE));
        (work.origins.contains_key(FILE), seen.dirty(FILE))
    };
    // Nothing committed since the base, then committed, then edited again.
    assert_eq!(scan(&repo), (false, true));
    commit(&repo, "one");
    assert_eq!(scan(&repo), (true, false));
    repo.write("old", "another path\n");
    commit(&repo, "two");
    repo.write(FILE, "second\n");
    assert_eq!(scan(&repo), (false, true));
    repo.git(&["checkout", "--", FILE]);

    // The same bytes written on both sides of a merge name two commits.
    repo.git(&["switch", "-c", "side", "main"]);
    repo.write(FILE, "first\n");
    commit(&repo, "same bytes");
    repo.git(&["merge", "--no-edit", "-"]);
    assert_eq!(scan(&repo), (false, false));
}

#[test]
fn trailer_requires_an_exact_change_and_clean_worktree() {
    let repo = Repo::new();
    repo.write(FILE, "shared bytes\n");
    let original = commit(&repo, "change the file");
    repo.git(&["switch", "-c", "copy", "main"]);
    repo.git(&["cherry-pick", "-x", &original]);
    let picked = repo.git(&["rev-parse", "HEAD"]);
    let mut observer = repo.observe();
    let work = observer.rescan().unwrap();
    assert_eq!(work.cherry_picks[&picked], original);
    repo.write(FILE, "edited again\n");
    assert!(observer.rescan().unwrap().cherry_picks.is_empty());
    commit(
        &repo,
        &format!("fake\n\n(cherry picked from commit {original})"),
    );
    assert!(observer.rescan().unwrap().cherry_picks.is_empty());
}

#[test]
fn an_expired_reflog_does_not_turn_matching_commits_into_proof() {
    let repo = Repo::new();
    repo.write(FILE, "same\n");
    let source = commit(&repo, "same message");
    repo.git(&["switch", "-c", "copy", "main"]);
    repo.write("old", "different parent\n");
    commit(&repo, "unrelated");
    repo.git(&["cherry-pick", &source]);
    repo.git(&["reflog", "delete", "HEAD@{0}"]);
    let work = repo.observe().rescan().unwrap();
    assert_ne!(work.origins[FILE], source);
    assert!(work.cherry_picks.is_empty());
}
