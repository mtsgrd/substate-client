use super::{Checkout, FILE, ORIGINAL, Repo, commits, edited, files, ranges};

#[test]
fn checkouts_on_different_bases_name_the_commit_that_last_changed_a_path() {
    let repo = Repo::new();
    // main moves on without touching FILE, and a later checkout starts there.
    let newer = repo.main.save("old", "newer\n");
    let later = repo.main.worktree("later");
    repo.write(FILE, &edited(&[("two", "2")]));
    later.write(FILE, &edited(&[("six", "6")]));
    later.write("old", "edited\n");
    assert_eq!(repo.scan().bases, commits([(FILE, &repo.base)]));
    assert_eq!(
        later.scan().bases,
        commits([(FILE, &repo.base), ("old", &newer)])
    );
}

#[test]
fn a_path_without_line_ranges_has_nothing_to_compare() {
    let repo = Repo::new();
    repo.write("data", "\0changed");
    let work = repo.scan();
    assert_eq!(
        (work.files, work.bases),
        (files([("data", "?")]), commits([]))
    );
}

/// A linked edit to line 6, where main then adds two lines above it and
/// changes the line after it. Returns main's commit.
fn passed_by_main() -> (Repo, String) {
    let repo = Repo::new();
    repo.write(FILE, &edited(&[("six", "6")]));
    let upstream = edited(&[("one", "zero\nhalf\none"), ("seven", "7")]);
    let tip = repo.main.save(FILE, &upstream);
    (repo, tip)
}

#[test]
fn ranges_map_onto_the_newer_contents_main_holds() {
    let (repo, tip) = passed_by_main();
    let work = repo.scan();
    let rebased = &work.rebased[FILE];
    assert_eq!(work.bases, commits([(FILE, &repo.base)]));
    // Lines 6 and 7 here: 8 and the replaced 9 there.
    assert_eq!(work.files, files([(FILE, "6-7")]));
    assert_eq!((&rebased.base, &rebased.lines), (&tip, &ranges("8-9")));
}

#[test]
fn ranges_map_only_once_main_has_newer_contents() {
    let repo = Repo::new();
    repo.write(FILE, &edited(&[("six", "6")]));
    assert!(repo.scan().rebased.is_empty());
}

#[test]
fn a_text_conversion_for_peoples_diffs_says_nothing_of_the_lines() {
    let (repo, _) = passed_by_main();
    repo.main.write(".git/info/attributes", "* diff=double\n");
    super::git(&repo.linked, &["config", "diff.double.textconv", "sed G"]);
    assert_eq!(repo.scan().rebased[FILE].lines, ranges("8-9"));
}

/// Two commits that landed under other IDs, before main changed one of the
/// files again. Returns the first as it landed.
fn landed_prefix() -> (Repo, String) {
    let repo = Repo::new();
    repo.save(FILE, &edited(&[("two", "published")]));
    repo.save("old", "also published\n");
    repo.main
        .git("commit --allow-empty -m unrelated\ncherry-pick topic~1 topic");
    let first = repo.git("rev-parse main~1");
    repo.main.save("old", "later upstream edit\n");
    (repo, first)
}

#[test]
fn landed_prefix_excludes_published_commits_and_preserves_staged_work() {
    let (repo, first) = landed_prefix();
    let (mut watch, before) = repo.watching();
    repo.stage(FILE, &edited(&[("two", "published"), ("six", "new work")]));
    repo.write(FILE, &edited(&[("two", "published")]));
    let staged = watch.scan();
    assert_eq!(before.files, files([]));
    assert_eq!(staged.files, files([(FILE, "6-7")]));
    assert_eq!(staged.bases, commits([(FILE, &first)]));
}

#[test]
fn a_commit_after_a_landed_prefix_is_the_only_one_reported() {
    let (repo, first) = landed_prefix();
    let new = repo.save(FILE, &edited(&[("two", "published"), ("six", "new work")]));
    let work = repo.scan();
    assert_eq!(work.files, files([(FILE, "6-7")]));
    assert_eq!(work.bases, commits([(FILE, &first)]));
    assert_eq!(work.origins, commits([(FILE, &new)]));
}

#[test]
fn matching_commit_metadata_cannot_hide_a_different_change() {
    let repo = Repo::new();
    repo.save(FILE, &ORIGINAL.replace("two", "topic"));
    repo.main.write(FILE, &ORIGINAL.replace("two", "main"));
    repo.main.git("commit -a -C topic");
    let work = repo.scan();
    assert_eq!(
        (work.base, work.files),
        (repo.base.clone(), files([(FILE, "2-3")]))
    );
}
