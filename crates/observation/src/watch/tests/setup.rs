use super::{Repo, git, live::receive};
use crate::{LiveObserver, SetupIssue, default_branch, setup_issue};
use std::io;

fn issue(repo: &Repo) -> SetupIssue {
    let error = LiveObserver::new(&repo.linked, None, false).err().unwrap();
    setup_issue(&error).unwrap()
}

#[test]
fn automatic_setup_requires_a_selected_remote_with_a_resolvable_default() {
    let repo = Repo::new();
    repo.git(&["remote", "add", "fork", "."]);
    assert_eq!(issue(&repo), SetupIssue::RemoteHead);
    repo.remote("source", ".", "main", &repo.base);
    assert_eq!(issue(&repo), SetupIssue::RemoteChoice);
    repo.git(&["config", "substate.remote", "missing"]);
    assert_eq!(issue(&repo), SetupIssue::RemoteChoice);
    repo.git(&["config", "substate.remote", "fork"]);
    let (head, target) = ("refs/remotes/fork/HEAD", "refs/remotes/fork/trunk");
    repo.git(&["symbolic-ref", head, "refs/remotes/source/main"]);
    assert_eq!(default_branch(&repo.linked), None);
    repo.git(&["symbolic-ref", head, target]);
    assert_eq!(issue(&repo), SetupIssue::RemoteHead);
    assert_eq!(default_branch(&repo.linked).as_deref(), Some("trunk"));
    repo.git(&["update-ref", target, &repo.base]);
    let mut observer = LiveObserver::new(&repo.linked, None, false).unwrap();
    assert_eq!(receive(&mut observer).unwrap().base, repo.base);
}

#[test]
fn local_setup_distinguishes_unborn_unrelated_and_missing_main() {
    let repo = Repo::new();
    repo.git(&["switch", "--orphan", "new"]);
    assert_eq!(issue(&repo), SetupIssue::NoCommit);
    repo.git(&["commit", "--allow-empty", "-m", "unrelated"]);
    assert_eq!(issue(&repo), SetupIssue::NoMergeBase);
    git(&repo.main, &["branch", "-m", "trunk"]);
    assert_eq!(issue(&repo), SetupIssue::LocalMain);
    assert_eq!(default_branch(&repo.linked), None);
    repo.git(&["switch", "topic"]);
    repo.git(&["branch", "main"]);
    assert_eq!(default_branch(&repo.linked).as_deref(), Some("main"));
    let mut observer = LiveObserver::new(&repo.linked, None, false).unwrap();
    assert_eq!(receive(&mut observer).unwrap().base, repo.base);
}

#[test]
fn arbitrary_error_messages_never_classify_as_setup_issues() {
    let error = io::Error::new(
        io::ErrorKind::InvalidInput,
        SetupIssue::RemoteHead.to_string(),
    );
    assert_eq!(setup_issue(&error), None);
}
