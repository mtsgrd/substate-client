use super::{FILE, GitObserver, ORIGINAL, Repo, git};
use std::fs;

#[test]
fn checkouts_on_different_bases_name_the_commit_that_last_changed_a_path() {
    let repo = Repo::new();
    // main moves on without touching FILE, and a later checkout starts there.
    fs::write(repo.main.join("old"), "newer\n").unwrap();
    git(&repo.main, &["commit", "-am", "unrelated"]);
    let later = repo.linked.with_file_name("later");
    git(
        &repo.main,
        &["worktree", "add", "-b", "later", later.to_str().unwrap()],
    );

    repo.write(FILE, &ORIGINAL.replace("two", "2"));
    repo.write("data", "\0changed");
    fs::write(later.join(FILE), ORIGINAL.replace("six", "6")).unwrap();
    fs::write(later.join("old"), "edited\n").unwrap();

    let a = repo.observe().rescan().unwrap();
    let b = GitObserver::new(&later, "main").unwrap().rescan().unwrap();
    assert_ne!(a.base, b.base);
    assert_eq!(a.bases[FILE], repo.base);
    assert_eq!(b.bases[FILE], repo.base);
    // Its base holds the newer contents, which the first checkout lacks.
    assert_eq!(b.bases["old"], b.base);
    // A path without line ranges has nothing to compare.
    assert_eq!(a.files["data"], None);
    assert!(!a.bases.contains_key("data"));
}

#[test]
fn ranges_map_onto_the_newer_contents_main_holds() {
    let repo = Repo::new();
    repo.write(FILE, &ORIGINAL.replace("six", "6"));
    let mut observer = repo.observe();
    assert!(observer.rescan().unwrap().rebased.is_empty());
    // main adds two lines above the edit and changes the line after it.
    fs::write(
        repo.main.join(FILE),
        ORIGINAL
            .replace("one", "zero\nhalf\none")
            .replace("seven", "7"),
    )
    .unwrap();
    git(&repo.main, &["commit", "-am", "upstream"]);
    let work = observer.rescan().unwrap();
    assert_eq!(work.bases[FILE], repo.base);
    let rebased = &work.rebased[FILE];
    assert_eq!(rebased.base, git(&repo.main, &["rev-parse", "main"]));
    // Lines 6 and 7 here: 8 and the replaced 9 there.
    assert_eq!(work.files[FILE], Some(vec![super::lines(6, 7)]));
    assert_eq!(rebased.lines, [super::lines(8, 9)]);
    // A text conversion for people's diffs says nothing of the lines.
    fs::write(repo.main.join(".git/info/attributes"), "* diff=double\n").unwrap();
    repo.git(&["config", "diff.double.textconv", "sed G"]);
    let converted = observer.rescan().unwrap();
    assert_eq!(converted.rebased[FILE].lines, [super::lines(8, 9)]);
}

#[test]
fn landed_prefix_excludes_only_published_commits_and_preserves_staged_work() {
    let repo = Repo::new();
    let published = ORIGINAL.replace("two", "published");
    repo.write(FILE, &published);
    repo.git(&["commit", "-am", "first"]);
    repo.write("old", "also published\n");
    repo.git(&["commit", "-am", "second"]);
    git(&repo.main, &["commit", "--allow-empty", "-m", "unrelated"]);
    git(&repo.main, &["cherry-pick", "topic~1", "topic"]);
    let first = repo.git(&["rev-parse", "main~1"]);
    fs::write(repo.main.join("old"), "later upstream edit\n").unwrap();
    git(&repo.main, &["commit", "-am", "upstream only"]);

    let mut observer = repo.observe();
    assert!(observer.rescan().unwrap().files.is_empty());
    repo.write(FILE, &published.replace("six", "new work"));
    repo.git(&["add", FILE]);
    repo.write(FILE, &published);
    let staged = observer.rescan().unwrap();
    assert_eq!(staged.files.len(), 1);
    assert_eq!(staged.files[FILE], Some(vec![super::lines(6, 7)]));
    assert_eq!(staged.bases[FILE], first);

    repo.git(&["restore", FILE]);
    repo.git(&["commit", "-m", "unpublished"]);
    let work = observer.rescan().unwrap();
    assert_eq!(work.files, staged.files);
    assert_eq!(work.bases, staged.bases);
    assert_eq!(work.origins[FILE], repo.git(&["rev-parse", "HEAD"]));
}

#[test]
fn matching_commit_metadata_cannot_hide_a_different_change() {
    let repo = Repo::new();
    repo.write(FILE, &ORIGINAL.replace("two", "topic"));
    repo.git(&["commit", "-am", "same message"]);
    fs::write(repo.main.join(FILE), ORIGINAL.replace("two", "main")).unwrap();
    git(&repo.main, &["commit", "-a", "-C", "topic"]);
    let work = repo.observe().rescan().unwrap();
    assert_eq!(work.base, repo.base);
    assert_eq!(work.files[FILE], Some(vec![super::lines(2, 3)]));
}
