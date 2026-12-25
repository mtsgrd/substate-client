use super::*;
use std::fs;

use crate::worktrees::{Repo, git as run_git};

const RULE: &str =
    "export const LISTED = 'x';\nexport function hide() {}\n// whereas this is prose\n";

/// A repository with `rule.ts` on origin's main, and the two worktrees off it.
fn repo() -> (Repo, [Worktree; 2]) {
    let repo = Repo::new();
    fs::write(repo.main.join("rule.ts"), RULE).unwrap();
    commit(&repo.main, "rule");
    let base = run_git(&repo.main, &["rev-parse", "HEAD"]);
    run_git(
        &repo.main,
        &["remote", "add", "origin", "https://example.test/a.git"],
    );
    run_git(
        &repo.main,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    run_git(&repo.main, &["remote", "set-head", "origin", "main"]);
    run_git(&repo.main, &["switch", "-qc", "alice"]);
    run_git(&repo.linked, &["reset", "-q", "--hard", &base]);
    let at = |root: &Path, branch: &str| Worktree {
        root: root.to_owned(),
        base: base.clone(),
        head: base.clone(),
        branch: Some(branch.into()),
    };
    let pair = [at(&repo.main, "alice"), at(&repo.linked, "topic")];
    (repo, pair)
}

fn commit(root: &Path, message: &str) {
    run_git(root, &["add", "-A"]);
    run_git(root, &["commit", "-qm", message]);
}

fn clash(root: &Path, removes: bool, name: &str, other: Other) -> Clash {
    Clash {
        root: root.to_owned(),
        removes,
        name: name.into(),
        other,
    }
}

fn check(worktrees: &[Worktree]) -> Vec<Clash> {
    let found = NameCheck::default().clashes(worktrees, &BTreeSet::new());
    found.into_iter().collect()
}

#[test]
fn both_sides_hear_of_a_removed_name_the_other_still_uses() {
    let (repo, both) = repo();
    let (a, b) = (&repo.main, &repo.linked);
    // Neither is committed, and b's file is new to Git.
    fs::write(b.join("feature.ts"), "run(LISTED, hide); // whereas\n").unwrap();
    assert!(check(&both).is_empty());
    fs::write(a.join("rule.ts"), "").unwrap();
    fs::write(a.join("README.md"), "There is no LISTED.\n").unwrap();
    let mut expected = vec![];
    for name in ["LISTED", "hide"] {
        expected.push(clash(a, true, name, Other::Worktree(b.clone())));
        expected.push(clash(b, false, name, Other::Worktree(a.clone())));
    }
    expected.sort();
    assert_eq!(check(&both), expected);
}

#[test]
fn a_name_still_in_the_tree_or_only_in_prose_is_no_clash() {
    let (repo, both) = repo();
    let (a, b) = (&repo.main, &repo.linked);
    fs::write(b.join("notes.md"), "LISTED and hide\n").unwrap();
    fs::write(a.join("rule.ts"), "").unwrap();
    assert!(check(&both).is_empty());
    // Moved, not removed.
    fs::write(b.join("feature.ts"), "run(LISTED);\n").unwrap();
    fs::write(a.join("moved.ts"), "export const LISTED = 'x';\n").unwrap();
    assert!(check(&both).is_empty());
}

#[test]
fn pushed_branches_and_a_moved_main_count_though_no_one_here_has_them() {
    let (repo, [a, _]) = repo();
    let (main, linked) = (&repo.main, &repo.linked);
    fs::write(linked.join("feature.ts"), "run(LISTED);\n").unwrap();
    commit(linked, "feature");
    run_git(
        linked,
        &["update-ref", "refs/remotes/origin/bob/feature", "HEAD"],
    );
    fs::write(main.join("rule.ts"), "").unwrap();
    let alone = std::slice::from_ref(&a);
    let by = |name: &str| vec![clash(main, true, "LISTED", Other::Branch(name.into()))];
    assert_eq!(check(alone), by("bob/feature"));
    // Once it has landed, as another commit, main is who uses the name and
    // the branch left behind is no one's work.
    run_git(linked, &["commit", "-q", "--amend", "-m", "landed"]);
    run_git(linked, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert_eq!(check(alone), by("main"));
}

#[test]
fn a_worktree_that_moved_since_its_report_has_not_removed_what_main_did() {
    let (repo, both) = repo();
    let (main, linked) = (&repo.main, &repo.linked);
    fs::write(linked.join("feature.ts"), "run(LISTED);\n").unwrap();
    fs::write(main.join("rule.ts"), "").unwrap();
    commit(main, "someone else's removal");
    let mut names = NameCheck::default();
    assert!(names.clashes(&both, &BTreeSet::new()).is_empty());
    // Its next report says where it is, and then what it removes counts.
    let [mut a, b] = both;
    a.head = run_git(main, &["rev-parse", "HEAD"]);
    assert_eq!(names.clashes(&[a, b], &BTreeSet::new()).len(), 2);
}

#[test]
fn a_landed_branch_left_behind_does_not_use_what_main_has_since_removed() {
    let (repo, [a, _]) = repo();
    let (main, linked) = (&repo.main, &repo.linked);
    fs::write(linked.join("feature.ts"), "run(LISTED);\n").unwrap();
    commit(linked, "feature");
    run_git(
        linked,
        &["update-ref", "refs/remotes/origin/bob/feature", "HEAD"],
    );
    run_git(linked, &["commit", "-q", "--amend", "-m", "landed"]);
    fs::remove_file(linked.join("feature.ts")).unwrap();
    fs::write(linked.join("rule.ts"), "").unwrap();
    commit(linked, "removal");
    run_git(linked, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    fs::write(main.join("rule.ts"), "").unwrap();
    assert!(check(&[a]).is_empty());
}

#[test]
fn what_landed_is_not_its_branchs_however_main_has_changed_it_since() {
    let (repo, [mut a, mut b]) = repo();
    let (main, linked) = (&repo.main, &repo.linked);
    let base = b.base.clone();
    fs::write(linked.join("feature.ts"), "run(LISTED, 1);\n").unwrap();
    commit(linked, "feature");
    let feature = run_git(linked, &["rev-parse", "HEAD"]);
    run_git(
        linked,
        &["update-ref", "refs/remotes/origin/bob/feature", "HEAD"],
    );
    // It lands on top of another commit, and main then edits its line.
    run_git(linked, &["reset", "-q", "--hard", &base]);
    fs::write(linked.join("other.ts"), "").unwrap();
    commit(linked, "other");
    run_git(linked, &["cherry-pick", &feature]);
    fs::write(linked.join("feature.ts"), "run(LISTED, 2);\n").unwrap();
    commit(linked, "edit");
    run_git(linked, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    // a is on that main and removes the name everywhere.
    run_git(main, &["reset", "-q", "--hard", "origin/main"]);
    a.base = run_git(main, &["rev-parse", "HEAD"]);
    a.head.clone_from(&a.base);
    fs::write(main.join("rule.ts"), "").unwrap();
    fs::write(main.join("feature.ts"), "run(2);\n").unwrap();
    assert!(check(std::slice::from_ref(&a)).is_empty());
    // Nor is it its worktree's, until that uses the name anew.
    run_git(linked, &["reset", "-q", "--hard", &feature]);
    b.head = feature;
    let both = [a, b];
    assert!(check(&both).is_empty());
    fs::write(linked.join("more.ts"), "run(LISTED);\n").unwrap();
    assert_eq!(check(&both).len(), 2);
}

#[test]
fn a_worktree_is_read_again_only_when_it_changed() {
    let (repo, both) = repo();
    fs::write(repo.linked.join("feature.ts"), "run(LISTED);\n").unwrap();
    fs::write(repo.main.join("rule.ts"), "").unwrap();
    let mut names = NameCheck::default();
    assert_eq!(names.clashes(&both, &BTreeSet::new()).len(), 2);
    fs::remove_file(repo.linked.join("feature.ts")).unwrap();
    assert_eq!(names.clashes(&both, &BTreeSet::new()).len(), 2);
    let changed = BTreeSet::from([repo.linked.clone()]);
    assert!(names.clashes(&both, &changed).is_empty());
}
