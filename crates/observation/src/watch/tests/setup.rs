use super::{Checkout, Repo, live::live};
use crate::{LiveObserver, SetupIssue, default_branch, setup_issue};
use std::io;

fn issue(repo: &Repo) -> Option<SetupIssue> {
    let error = LiveObserver::new(&repo.linked, None, false).err().unwrap();
    setup_issue(&error)
}

#[test]
fn automatic_setup_requires_a_selected_remote_with_a_resolvable_default() {
    let repo = Repo::new();
    repo.remote("source", ".", "main", "HEAD");
    // Each builds on the one before.
    for (command, expected) in [
        ("remote add fork .", SetupIssue::RemoteChoice),
        ("config substate.remote missing", SetupIssue::RemoteChoice),
        ("config substate.remote fork", SetupIssue::RemoteHead),
        (
            "symbolic-ref refs/remotes/fork/HEAD refs/remotes/fork/trunk",
            SetupIssue::RemoteHead,
        ),
    ] {
        repo.git(command);
        assert_eq!(issue(&repo), Some(expected), "{command}");
    }
}

#[test]
fn an_only_remote_without_a_default_is_an_issue_until_it_has_one() {
    let repo = Repo::new();
    repo.git("remote add fork .");
    let before = issue(&repo);
    repo.fetched("fork/trunk", "HEAD");
    repo.git("remote set-head fork trunk");
    assert_eq!(before, Some(SetupIssue::RemoteHead));
    assert_eq!(live(&repo, false).1.base, repo.base);
}

#[test]
fn a_default_branch_is_named_before_its_ref_exists_but_only_as_its_remotes_own() {
    let repo = Repo::new();
    repo.git("remote add fork .");
    for (target, expected) in [("source/main", None), ("fork/trunk", Some("trunk"))] {
        repo.git(&format!(
            "symbolic-ref refs/remotes/fork/HEAD refs/remotes/{target}"
        ));
        assert_eq!(default_branch(&repo.linked).as_deref(), expected);
    }
}

#[test]
fn local_setup_distinguishes_unborn_unrelated_and_missing_main() {
    let repo = Repo::new();
    for (command, expected) in [
        ("switch --orphan new", SetupIssue::NoCommit),
        ("commit --allow-empty -m unrelated", SetupIssue::NoMergeBase),
        ("branch -m main trunk", SetupIssue::LocalMain),
    ] {
        repo.git(command);
        assert_eq!(issue(&repo), Some(expected), "{command}");
    }
}

#[test]
fn a_local_default_is_main_once_there_is_one() {
    let repo = Repo::new();
    repo.git("branch -m main trunk");
    let before = default_branch(&repo.linked);
    repo.git("branch main");
    assert_eq!(
        (before, default_branch(&repo.linked)),
        (None, Some("main".into()))
    );
    assert_eq!(live(&repo, false).1.base, repo.base);
}

#[test]
fn arbitrary_error_messages_never_classify_as_setup_issues() {
    let error = io::Error::new(
        io::ErrorKind::InvalidInput,
        SetupIssue::RemoteHead.to_string(),
    );
    assert_eq!(setup_issue(&error), None);
}
