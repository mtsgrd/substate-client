use super::{Repo, next};
use crate::repository_name;

#[test]
fn rewrites_and_push_targets_do_not_decide_the_display_name() {
    let repo = Repo::new();
    repo.git(&["remote", "add", "origin", "../local/Project.git"]);
    repo.git(&[
        "config",
        "url.https://code.example/Team/.insteadOf",
        "../local/",
    ]);
    repo.git(&["config", "remote.origin.pushurl", "git@host:Me/Project.git"]);
    assert_eq!(
        repo.git(&["remote", "get-url", "origin"]),
        "https://code.example/Team/Project.git"
    );
    assert_eq!(repository_name(&repo.linked), None);
    repo.git(&["config", "remote.origin.url", "git@host:Team/Project.git"]);
    assert_eq!(
        repository_name(&repo.linked).as_deref(),
        Some("Team/Project")
    );
    repo.git(&["config", "branch.topic.remote", "origin"]);
    repo.git(&["config", "--add", "branch.topic.remote", "origin"]);
    assert_eq!(repository_name(&repo.linked), None);
}

#[test]
fn dashboard_name_follows_the_checked_out_branch_independently_of_comparison() {
    let repo = Repo::new();
    assert_eq!(repository_name(&repo.linked), None);
    repo.remote(
        "fork",
        "git@code.example:Me/Project.git",
        "topic",
        &repo.base,
    );
    assert_eq!(repository_name(&repo.linked), None);
    repo.remote(
        "origin",
        "https://github.com/Team/Project.git",
        "main",
        &repo.base,
    );
    repo.git(&["config", "substate.remote", "origin"]);
    repo.git(&["branch", "--set-upstream-to=fork/topic"]);
    assert_eq!(repository_name(&repo.linked).as_deref(), Some("Me/Project"));
    assert_eq!(repository_name(&repo.main).as_deref(), Some("Team/Project"));

    let (_, snapshot) = next(repo.observe());
    assert_eq!(snapshot.git.unwrap().slug, "team/project");
    assert!(snapshot.repository_name.is_none());
    assert!(snapshot.task_title.is_none());

    repo.git(&["switch", "--detach"]);
    assert_eq!(
        repository_name(&repo.linked).as_deref(),
        Some("Team/Project")
    );
}

#[test]
fn unsafe_or_ambiguous_tracking_config_never_falls_back_to_another_fork() {
    let repo = Repo::new();
    repo.remote(
        "origin",
        "https://code.example/Team/Project.git",
        "main",
        &repo.base,
    );
    repo.remote(
        "fork",
        "ssh://git@host:2222/Me/Project",
        "topic",
        &repo.base,
    );
    repo.git(&["branch", "--set-upstream-to=fork/topic"]);
    assert_eq!(repository_name(&repo.linked).as_deref(), Some("Me/Project"));
    for url in [
        "../local/checkout.git",
        "https://user:placeholder@code.example/Me/Project.git",
        "git@host:Me/Project.git\n",
        "git@host:Me/Project.git?key=placeholder",
    ] {
        repo.git(&["config", "remote.fork.url", url]);
        assert_eq!(repository_name(&repo.linked), None);
    }
    repo.git(&["config", "remote.fork.url", "git@host:Me/Project"]);
    repo.git(&[
        "config",
        "--add",
        "remote.fork.url",
        "git@host:Other/Project",
    ]);
    assert_eq!(repository_name(&repo.linked), None);
    repo.git(&["config", "--unset-all", "remote.fork.url"]);
    assert_eq!(repository_name(&repo.linked), None);
    repo.git(&["branch", "--unset-upstream"]);
    assert_eq!(
        repository_name(&repo.linked).as_deref(),
        Some("Team/Project")
    );
}
