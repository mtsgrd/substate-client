use super::*;
use crate::testing::{Checkout, Repo};

const RULE: &str =
    "export const LISTED = 'x';\nexport function hide() {}\n// whereas this is prose\n";
/// What uses a name of the rule's.
const USE: &str = "run(LISTED);\n";

/// A repository with `rule.ts` on origin's main, and two worktrees off it:
/// `a`, the main checkout, and `b`, the linked one.
struct Pair {
    repo: Repo,
    both: [Worktree; 2],
}

fn pair() -> Pair {
    let repo = Repo::new();
    let base = repo.main.save("rule.ts", RULE);
    repo.remote("origin", "https://example.test/a.git", "main", &base);
    repo.main.git("switch -c alice");
    repo.git("reset --hard main");
    let at = |root: &Path, branch: &str| Worktree {
        root: root.to_owned(),
        base: base.clone(),
        head: base.clone(),
        branch: Some(branch.into()),
    };
    let both = [at(&repo.main, "alice"), at(&repo.linked, "topic")];
    Pair { repo, both }
}

impl Pair {
    fn a(&self) -> &Path {
        &self.repo.main
    }

    fn b(&self) -> &Path {
        &self.repo.linked
    }

    /// The clashes `a` has with what is on branches, with no one in `b`.
    fn alone(&self) -> Vec<Clash> {
        check(&self.both[..1])
    }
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
    let pair = pair();
    let (a, b) = (pair.a(), pair.b());
    // Neither is committed, and b's file is new to Git.
    b.write("feature.ts", "run(LISTED, hide); // whereas\n");
    a.write("rule.ts", "");
    a.write("README.md", "There is no LISTED.\n");
    let mut expected = ["LISTED", "hide"]
        .map(|name| {
            let removed = clash(a, true, name, Other::Worktree(b.to_owned()));
            [
                removed,
                clash(b, false, name, Other::Worktree(a.to_owned())),
            ]
        })
        .concat();
    expected.sort();
    assert_eq!(check(&pair.both), expected);
}

#[test]
fn a_name_no_one_removes_only_in_prose_or_moved_is_no_clash() {
    for (rule, elsewhere, user) in [
        (RULE, "", "feature.ts"),
        ("", "", "notes.md"),
        ("", "export const LISTED = 'x';\n", "feature.ts"),
    ] {
        let pair = pair();
        pair.b().write(user, USE);
        pair.a().write("rule.ts", rule);
        pair.a().write("moved.ts", elsewhere);
        assert_eq!(check(&pair.both), []);
    }
}

/// `b` pushes a use of the name as bob/feature, with no one left to report
/// it, and `a` removes the name.
fn pushed() -> Pair {
    let pair = pair();
    pair.b().save("feature.ts", USE);
    pair.b().fetched("origin/bob/feature", "HEAD");
    pair.a().write("rule.ts", "");
    pair
}

#[test]
fn a_pushed_branch_counts_though_no_one_here_has_it() {
    let pair = pushed();
    let by = Other::Branch("bob/feature".into());
    assert_eq!(pair.alone(), [clash(pair.a(), true, "LISTED", by)]);
}

#[test]
fn a_landed_use_is_mains_and_no_longer_its_branchs() {
    let pair = pushed();
    // It lands as another commit, and the branch left behind is no one's work.
    pair.b().git("commit --amend -m landed");
    pair.b().fetched("origin/main", "HEAD");
    let by = Other::Branch("main".into());
    assert_eq!(pair.alone(), [clash(pair.a(), true, "LISTED", by)]);
}

#[test]
fn a_landed_branch_left_behind_does_not_use_what_main_has_since_removed() {
    let pair = pushed();
    pair.b().git("commit --amend -m landed\nrm feature.ts");
    pair.b().save("rule.ts", "");
    pair.b().fetched("origin/main", "HEAD");
    assert_eq!(pair.alone(), []);
}

#[test]
fn a_worktree_that_moved_since_its_report_has_not_removed_what_main_did() {
    let mut pair = pair();
    pair.b().write("feature.ts", USE);
    let removal = pair.a().save("rule.ts", "");
    let mut names = NameCheck::default();
    let moved = names.clashes(&pair.both, &BTreeSet::new()).len();
    // Its next report says where it is, and then what it removes counts.
    pair.both[0].head = removal;
    let reported = names.clashes(&pair.both, &BTreeSet::new()).len();
    assert_eq!((moved, reported), (0, 2));
}

/// `b`'s feature lands on top of another commit and main then edits its
/// line. `a` is on that main and removes the name everywhere, while `b` is
/// still on the branch as it was.
fn edited_since_it_landed() -> Pair {
    let mut pair = pair();
    let base = pair.both[1].base.clone();
    let feature = pair.b().save("feature.ts", "run(LISTED, 1);\n");
    pair.b().fetched("origin/bob/feature", &feature);
    pair.b().git(&format!("reset --hard {base}"));
    pair.b().save("other.ts", "");
    pair.b().git(&format!("cherry-pick {feature}"));
    let main = pair.b().save("feature.ts", "run(LISTED, 2);\n");
    pair.b().fetched("origin/main", &main);
    pair.b().git(&format!("reset --hard {feature}"));
    pair.a().git(&format!("reset --hard {main}"));
    pair.a().write("rule.ts", "");
    pair.a().write("feature.ts", "run(2);\n");
    pair.both[0].base.clone_from(&main);
    pair.both[0].head = main;
    pair.both[1].head = feature;
    pair
}

#[test]
fn what_landed_is_not_its_branchs_however_main_has_changed_it_since() {
    let pair = edited_since_it_landed();
    assert_eq!((pair.alone(), check(&pair.both)), (vec![], vec![]));
}

#[test]
fn a_worktree_left_behind_counts_once_it_uses_the_name_anew() {
    let pair = edited_since_it_landed();
    pair.b().write("more.ts", USE);
    assert_eq!(check(&pair.both).len(), 2);
}

#[test]
fn a_worktree_is_read_again_only_when_it_changed() {
    let pair = pair();
    pair.b().write("feature.ts", USE);
    pair.a().write("rule.ts", "");
    let mut names = NameCheck::default();
    names.clashes(&pair.both, &BTreeSet::new());
    pair.b().delete("feature.ts");
    let changes = [BTreeSet::new(), BTreeSet::from([pair.b().to_owned()])];
    assert_eq!(
        changes.map(|changed| names.clashes(&pair.both, &changed).len()),
        [2, 0]
    );
}
