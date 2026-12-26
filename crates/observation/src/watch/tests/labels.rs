use super::{Checkout, Repo};
use crate::repository_name;

const TEAM: &str = "https://code.example/Team/Project.git";

/// A topic tracking the fork, where origin is the team's.
fn forked() -> Repo {
    let repo = Repo::new();
    repo.remote("origin", TEAM, "main", "HEAD");
    repo.remote("fork", "ssh://git@host:2222/Me/Project", "topic", "HEAD");
    repo.git("config substate.remote origin\nbranch --set-upstream-to=fork/topic");
    repo
}

fn name(repo: &Repo) -> Option<String> {
    repository_name(&repo.linked)
}

#[test]
fn rewrites_and_push_targets_do_not_decide_the_display_name() {
    let repo = Repo::new();
    repo.git("remote add origin ../local/Project.git");
    repo.git("config url.https://code.example/Team/.insteadOf ../local/");
    repo.git("config remote.origin.pushurl git@host:Me/Project.git");
    assert_eq!(repo.git("remote get-url origin"), TEAM);
    assert_eq!(name(&repo), None);
}

#[test]
fn a_push_target_does_not_replace_the_name_of_the_remote() {
    let repo = Repo::new();
    repo.git("remote add origin git@host:Team/Project.git");
    repo.git("config remote.origin.pushurl git@host:Me/Project.git");
    assert_eq!(name(&repo).as_deref(), Some("Team/Project"));
}

#[test]
fn a_lone_remote_that_is_not_origin_names_only_the_branch_that_tracks_it() {
    let repo = Repo::new();
    let before = name(&repo);
    repo.remote("fork", "git@code.example:Me/Project.git", "topic", "HEAD");
    assert_eq!((before, name(&repo)), (None, None));
}

#[test]
fn dashboard_name_follows_the_checked_out_branch() {
    let repo = forked();
    let names = [&repo.linked, &repo.main].map(|root| repository_name(root).unwrap());
    repo.git("switch --detach");
    assert_eq!(names, ["Me/Project", "Team/Project"]);
    assert_eq!(name(&repo).as_deref(), Some("Team/Project"));
}

#[test]
fn a_report_carries_the_compared_remote_and_no_dashboard_name() {
    let repo = forked();
    repo.git("remote set-url origin https://github.com/Team/Project.git");
    let work = repo.scan();
    assert_eq!(work.git.unwrap().slug, "team/project");
    assert_eq!((work.repository_name, work.task_title), (None, None));
}

#[test]
fn unsafe_or_ambiguous_tracking_config_never_falls_back_to_another_fork() {
    for config in [
        "remote.fork.url ../local/checkout.git",
        "remote.fork.url https://user:placeholder@code.example/Me/Project.git",
        "remote.fork.url git@host:Me/Project.git?key=placeholder",
        "--add remote.fork.url git@host:Other/Project",
        "--unset-all remote.fork.url",
        "--add branch.topic.remote origin",
    ] {
        let repo = forked();
        repo.git(&format!("config {config}"));
        assert_eq!(name(&repo), None, "{config}");
    }
}

#[test]
fn a_url_with_a_line_break_gives_no_name() {
    let repo = forked();
    super::git(
        &repo.linked,
        &["config", "remote.fork.url", "git@host:Me/Project.git\n"],
    );
    assert_eq!(name(&repo), None);
}

#[test]
fn a_branch_that_tracks_nothing_takes_origins_name() {
    let repo = forked();
    repo.git("branch --unset-upstream");
    assert_eq!(name(&repo).as_deref(), Some("Team/Project"));
}
