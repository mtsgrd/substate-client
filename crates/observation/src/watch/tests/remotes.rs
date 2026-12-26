//! Which remote and branch a checkout is compared with, and what a report
//! says of them.
use super::{Checkout, GITHUB, GitObserver, Repo, Watch, files};
use substate_protocol::github::GitContext;

const PERSONAL: &str = "https://user:placeholder@github.com/Me/Project.git";

#[test]
fn follows_the_remote_default_even_when_its_target_changes() {
    let repo = Repo::new();
    repo.remote("upstream", ".", "trunk", &repo.base);
    let tip = repo.save("old", "new\n");
    repo.fetched("upstream/release", &tip);
    let (mut watch, before) = repo.following();
    repo.main.git("remote set-head upstream release");
    let after = watch.next();
    assert_eq!(
        (before.base, after.base, after.files),
        (repo.base.clone(), tip, files([]))
    );
}

#[test]
fn missing_or_ambiguous_remote_defaults_require_an_explicit_choice() {
    let repo = Repo::new();
    for remotes in [
        "version",
        "remote add origin .\nupdate-ref refs/remotes/origin/main HEAD",
        "remote set-head origin main\nremote add upstream .",
    ] {
        repo.git(remotes);
        assert!(GitObserver::from_remote_default(&repo.linked).is_err());
    }
    // Naming the branch leaves open which remote's repository this is.
    assert!(GitObserver::new(&repo.linked, "refs/remotes/origin/main").is_err());
}

#[test]
fn a_named_branch_needs_only_the_choice_of_its_remote() {
    let repo = Repo::new();
    repo.remote("origin", ".", "main", &repo.base);
    repo.git("remote add upstream .\nconfig --local substate.remote origin");
    let mut watch = Watch::on(GitObserver::new(&repo.linked, "refs/remotes/origin/main"));
    assert_eq!(watch.next().base, repo.base);
}

#[test]
fn a_packed_ref_moved_from_another_checkout_moves_the_base() {
    let repo = Repo::new();
    repo.remote("origin", ".", "main", &repo.base);
    let tip = repo.save("old", "new\n");
    repo.git("pack-refs --all");
    let (mut watch, before) = repo.following();
    repo.main.fetched("origin/main", &tip);
    let reports = [before, watch.next()].map(|work| (work.base, work.files));
    assert_eq!(
        reports,
        [
            (repo.base.clone(), files([("old", "1-2")])),
            (tip, files([]))
        ]
    );
}

#[test]
fn a_switch_of_branch_recomputes_the_merge_base() {
    let repo = Repo::new();
    repo.git("branch other");
    let tip = repo.save("old", "new\n");
    repo.remote("origin", ".", "main", &tip);
    let (mut watch, before) = repo.following();
    repo.git("switch other");
    let after = watch.next();
    assert_eq!(
        (before.base, after.base, after.files),
        (tip, repo.base.clone(), files([]))
    );
}

#[test]
fn branch_head_and_tracking_changes_wake_without_range_changes() {
    let repo = Repo::new();
    repo.remote("fork", GITHUB, "trunk", "HEAD");
    repo.fetched("fork/review", "HEAD");
    let (mut watch, before) = repo.following();
    // Each builds on the one before. The upstream is given as a revision.
    for (command, branch, upstream) in [
        ("switch -c feature/login", Some("feature/login"), None),
        ("commit --allow-empty -m tip", Some("feature/login"), None),
        // The branch being tracked can have a different name from the local one.
        (
            "branch --set-upstream-to=fork/review",
            Some("feature/login"),
            Some("main"),
        ),
        (
            "update-ref refs/remotes/fork/review HEAD",
            Some("feature/login"),
            Some("HEAD"),
        ),
        (
            "update-ref -d refs/remotes/fork/review",
            Some("feature/login"),
            None,
        ),
        ("switch --detach", None, None),
    ] {
        repo.git(command);
        let work = watch.next();
        let expected = GitContext {
            branch: branch.map(Into::into),
            head: repo.head(),
            upstream_head: upstream.map(|at| repo.git(&format!("rev-parse {at}"))),
            ..before.git.clone().unwrap()
        };
        assert_eq!(
            (work.git, work.base, work.files),
            (Some(expected), repo.base.clone(), files([]))
        );
    }
}

#[test]
fn a_new_branch_has_its_own_name_and_no_upstream() {
    let repo = Repo::new();
    repo.remote("fork", GITHUB, "trunk", "HEAD");
    let git = repo.following().1.git.unwrap();
    assert_eq!(
        (git.slug.as_str(), git.branch.as_deref()),
        ("team/project", Some("topic"))
    );
    assert_eq!((git.head, git.upstream_head), (repo.base.clone(), None));
}

#[test]
fn sha256_checkouts_report_their_github_context() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    root.git("init --object-format=sha256 -b main\ncommit --allow-empty -m base");
    root.remote("origin", GITHUB, "main", "HEAD");
    assert_eq!(root.following().1.git.unwrap().head, root.head());
}

/// A topic that tracks a personal fork while another remote already has its
/// one commit, with `chosen` as the remote to follow.
fn forked(chosen: &str) -> Repo {
    let repo = Repo::new();
    repo.save("old", "new\n");
    repo.remote("personal", PERSONAL, "trunk", "main");
    repo.remote("source", GITHUB, "stable", "HEAD");
    repo.git("branch --set-upstream-to=personal/trunk");
    repo.git(&format!("config --local substate.remote {chosen}"));
    repo
}

#[test]
fn a_choice_must_name_one_known_remote_and_its_error_keeps_urls_private() {
    let repo = forked("missing");
    for command in [
        "version",
        "config --local --add substate.remote source",
        "config --local --unset-all substate.remote",
    ] {
        repo.git(command);
        let error = GitObserver::from_remote_default(&repo.linked)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("substate.remote") && !error.contains("placeholder"),
            "{error}"
        );
    }
}

#[test]
fn a_chosen_fork_gives_its_identity_upstream_and_default() {
    let repo = forked("personal");
    let work = repo.following().1;
    let git = work.git.unwrap();
    assert_eq!(
        (git.slug.as_str(), git.upstream_head.as_ref()),
        ("me/project", Some(&repo.base))
    );
    assert_eq!(
        (work.base, work.files),
        (repo.base.clone(), files([("old", "1-2")]))
    );
}

#[test]
fn changing_the_choice_or_its_url_switches_identity_and_default() {
    let repo = forked("personal");
    let (mut watch, _) = repo.following();
    for (command, slug) in [
        ("config --local substate.remote source", "team/project"),
        (
            "remote set-url source ssh://git@github.com/Renamed/Project.git",
            "renamed/project",
        ),
    ] {
        repo.main.git(command);
        let work = watch.next();
        let git = work.git.unwrap();
        assert_eq!((git.slug.as_str(), git.upstream_head), (slug, None));
        assert_eq!((work.base, work.files), (repo.head(), files([])));
    }
}
