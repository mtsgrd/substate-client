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
