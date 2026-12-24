use std::fs;
use std::sync::mpsc;
use std::time::Duration;

use super::{GitObserver, Observer, change_channel, is_read};
use notify::{Event, EventKind, RecursiveMode, Watcher, event::Flag};
use substate_protocol::{Lines, WorkingSet};

use crate::worktrees::{FILE, ORIGINAL, Repo, git};

/// A loaded computer can tell of a file seconds after it changed.
const LATE: Duration = Duration::from_secs(30);

mod bases;
mod labels;
mod landed;
mod origins;
#[cfg(unix)]
mod setup;
mod transitions;

impl Repo {
    fn observe(&self) -> GitObserver {
        GitObserver::new(self.linked.join("src"), "main").unwrap()
    }

    fn write(&self, path: &str, content: &str) {
        fs::write(self.linked.join(path), content).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        git(&self.linked, args)
    }

    fn remote(&self, name: &str, url: &str, default: &str, tip: &str) {
        self.git(&["remote", "add", name, url]);
        self.git(&["update-ref", &format!("refs/remotes/{name}/{default}"), tip]);
        self.git(&["remote", "set-head", name, default]);
    }
}

fn lines(start: u32, end: u32) -> Lines {
    Lines {
        start: start.try_into().unwrap(),
        end: end.try_into().unwrap(),
    }
}

// Bound a regression in the blocking Observer contract without a poll loop.
fn next(mut observer: GitObserver) -> (GitObserver, WorkingSet) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let work = observer.next_snapshot().unwrap().unwrap();
        let _ = tx.send((observer, work));
    });
    rx.recv_timeout(Duration::from_secs(10)).unwrap()
}

#[test]
fn branch_index_and_worktree_use_the_same_base_lines() {
    let repo = Repo::new();
    repo.write(FILE, "ONE\nextra\ntwo\nthree\nfour\nfive\nsix\nseven\n");
    repo.git(&["commit", "-am", "branch edit"]);
    repo.write(FILE, "ONE\nextra\ntwo\nTHREE\nFOUR\nfive\nsix\nseven\n");
    repo.git(&["add", FILE]);
    repo.write(FILE, "ONE\nextra\ntwo\nTHREE\nFOUR\nfive\nsix\n");
    // A diverging default branch must not report someone else's changes.
    fs::remove_file(repo.main.join("old")).unwrap();
    git(&repo.main, &["commit", "-am", "main only"]);

    let (_, work) = next(repo.observe());
    assert_eq!(work.base, repo.base);
    assert_eq!(work.files.len(), 1);
    assert_eq!(
        work.files[FILE],
        Some(vec![lines(1, 2), lines(3, 5), lines(7, 8)])
    );
}

#[test]
fn staged_edits_survive_an_unstaged_restore_without_duplicate_ranges() {
    let repo = Repo::new();
    repo.write(FILE, "ONE\nTWO\nthree\nfour\nfive\nsix\nseven\n");
    repo.write("old", "staged\n");
    repo.git(&["add", FILE, "old"]);
    repo.write("old", "old\n");
    repo.write(FILE, "one\nTWO\nTHREE\nfour\nfive\nsix\nseven\n");
    let (_, work) = next(repo.observe());
    assert_eq!(work.files[FILE], Some(vec![lines(1, 4)]));
    assert_eq!(work.files["old"], Some(vec![lines(1, 2)]));
}

#[test]
fn untracked_is_opt_in_and_respects_standard_excludes() {
    let repo = Repo::new();
    repo.write("src/public", "new\n");
    repo.write("private.txt", "ignored\n");
    fs::write(repo.main.join(".git/info/exclude"), "local-only\n").unwrap();
    repo.write("local-only", "excluded\n");
    let (observer, work) = next(repo.observe());
    assert!(work.files.is_empty());
    let (_, work) = next(observer.include_untracked(true));
    assert_eq!(work.files, [("src/public".into(), None)].into());
}

#[test]
fn renames_and_binary_do_not_invent_lines_and_insertions_touch_their_neighbours() {
    let repo = Repo::new();
    let renamed = "renamed \"file\" β";
    repo.git(&["mv", "old", renamed]);
    repo.write("data", "\0changed");
    repo.write(FILE, &format!("inserted\n{ORIGINAL}"));
    repo.write("empty", "");
    repo.git(&["add", "empty"]);
    let (_, work) = next(repo.observe());
    assert_eq!(work.insertions[FILE], vec![lines(1, 1)]);
    assert_eq!(work.insertions[renamed], vec![lines(1, 1)]);
    assert_eq!(work.insertions.len(), 2);
    assert_eq!(work.files.len(), 5);
    assert_eq!(work.files["old"], Some(vec![lines(1, 2)]));
    assert_eq!(work.files[FILE], Some(vec![lines(1, 1)]));
    for path in [renamed, "empty", "data"] {
        assert_eq!(work.files[path], None);
    }
}

#[test]
fn inserted_lines_follow_the_worktree_and_touch_the_base_lines_beside_them() {
    let repo = Repo::new();
    repo.write(FILE, &format!("{ORIGINAL}staged only\n"));
    repo.git(&["add", FILE]);
    repo.write(FILE, ORIGINAL);
    let (observer, staged) = next(repo.observe());
    assert!(staged.insertions.is_empty());
    assert_eq!(staged.files[FILE], Some(vec![lines(7, 8)]));

    repo.write(FILE, &ORIGINAL.replace("two", "two\nnew\nmore"));
    let (observer, added) = next(observer);
    assert_eq!(added.insertions[FILE], vec![lines(3, 4)]);
    assert_eq!(added.files[FILE], Some(vec![lines(2, 3), lines(7, 8)]));

    repo.write(
        FILE,
        &ORIGINAL
            .replace("two", "two\nnew")
            .replace("six", "changed"),
    );
    let (_, mixed) = next(observer);
    assert_eq!(mixed.insertions[FILE], vec![lines(3, 3)]);
    assert_eq!(
        mixed.files[FILE],
        // The change to line 6 reaches line 7, beside the insertion.
        Some(vec![lines(2, 3), lines(6, 8)])
    );
}

#[test]
fn worktree_and_index_events_wake_and_reverts_clear() {
    let repo = Repo::new();
    let (observer, initial) = next(repo.observe());
    repo.write("private.log", "noise");
    repo.write("unsaved", "replacement\n");
    fs::rename(repo.linked.join("unsaved"), repo.linked.join(FILE)).unwrap();
    let (observer, edited) = next(observer);
    assert_eq!(edited.files[FILE], Some(vec![lines(1, 8)]));
    assert_ne!(initial.report, edited.report);

    repo.write(FILE, ORIGINAL);
    let (observer, clean) = next(observer);
    assert!(clean.files.is_empty());
    assert_ne!(initial.report, clean.report);

    // Only the linked worktree's index changes. The file stays in place.
    repo.git(&["rm", "--cached", "old"]);
    let (_, staged) = next(observer);
    assert_eq!(
        staged.files,
        [("old".into(), Some(vec![lines(1, 2)]))].into()
    );
}

#[test]
fn follows_the_remote_default_even_when_its_target_changes() {
    let repo = Repo::new();
    repo.git(&["remote", "add", "upstream", "."]);
    let head = "refs/remotes/upstream/HEAD";
    let trunk = "refs/remotes/upstream/trunk";
    let release = "refs/remotes/upstream/release";
    repo.git(&["update-ref", trunk, &repo.base]);
    repo.git(&["symbolic-ref", head, trunk]);
    repo.write("old", "new\n");
    repo.git(&["commit", "-am", "topic edit"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["update-ref", release, &tip]);

    let (observer, work) = next(GitObserver::from_remote_default(&repo.linked).unwrap());
    assert_eq!(work.base, repo.base);
    git(&repo.main, &["symbolic-ref", head, release]);
    let (_, advanced) = next(observer);
    assert_eq!(advanced.base, tip);
    assert!(advanced.files.is_empty());
}

#[test]
fn missing_or_ambiguous_remote_defaults_require_an_explicit_choice() {
    let repo = Repo::new();
    let automatic = || GitObserver::from_remote_default(&repo.linked);
    assert!(automatic().is_err());
    repo.git(&["remote", "add", "origin", "."]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &repo.base]);
    assert!(automatic().is_err());
    repo.git(&["remote", "set-head", "origin", "main"]);
    repo.git(&["remote", "add", "upstream", "."]);
    assert!(automatic().is_err());
    assert!(GitObserver::new(&repo.linked, "refs/remotes/origin/main").is_err());
    repo.git(&["config", "--local", "substate.remote", "origin"]);
    let (_, explicit) = next(GitObserver::new(&repo.linked, "refs/remotes/origin/main").unwrap());
    assert_eq!(explicit.base, repo.base);
}

#[test]
fn shared_refs_and_branch_switches_recompute_the_merge_base() {
    let repo = Repo::new();
    let remote = "refs/remotes/origin/main";
    repo.git(&["update-ref", remote, &repo.base]);
    repo.git(&["branch", "other"]);
    repo.write("old", "new\n");
    repo.git(&["commit", "-am", "topic edit"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["pack-refs", "--all"]);
    let (observer, work) = next(GitObserver::new(&repo.linked, remote).unwrap());
    assert_eq!(work.base, repo.base);
    assert_eq!(work.files["old"], Some(vec![lines(1, 2)]));

    git(&repo.main, &["update-ref", remote, &tip]);
    let (observer, advanced) = next(observer);
    assert_eq!(advanced.base, tip);
    assert!(advanced.files.is_empty());

    repo.git(&["switch", "other"]);
    let (_, switched) = next(observer);
    assert_eq!(switched.base, repo.base);
    assert!(switched.files.is_empty());
}

#[test]
fn branch_head_and_tracking_changes_wake_without_range_changes() {
    let repo = Repo::new();
    repo.remote("fork", "git@github.com:Me/Project.git", "trunk", &repo.base);
    repo.git(&["update-ref", "refs/remotes/fork/review", &repo.base]);
    let (observer, initial) = next(GitObserver::from_remote_default(&repo.linked).unwrap());
    let context = initial.git.unwrap();
    assert_eq!(context.slug, "me/project");
    assert_eq!(context.branch.as_deref(), Some("topic"));
    assert_eq!(context.head, repo.base);
    assert!(context.upstream_head.is_none());

    repo.git(&["switch", "-c", "feature/login"]);
    let (observer, switched) = next(observer);
    assert_eq!(
        switched.git.unwrap().branch.as_deref(),
        Some("feature/login")
    );
    repo.git(&["commit", "--allow-empty", "-m", "advance head only"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    let (observer, committed) = next(observer);
    assert_eq!(committed.git.unwrap().head, tip);

    // The branch being tracked can have a different name from the local one.
    repo.git(&["branch", "--set-upstream-to=fork/review"]);
    let (observer, tracking) = next(observer);
    assert_eq!(
        tracking.git.unwrap().upstream_head.as_ref(),
        Some(&repo.base)
    );
    git(
        &repo.main,
        &["update-ref", "refs/remotes/fork/review", &tip],
    );
    let (observer, fetched) = next(observer);
    assert_eq!(fetched.git.unwrap().upstream_head, Some(tip.clone()));
    assert_eq!(initial.base, fetched.base);
    assert!(initial.files.is_empty() && fetched.files.is_empty());

    repo.git(&["update-ref", "-d", "refs/remotes/fork/review"]);
    let (observer, deleted) = next(observer);
    assert!(deleted.git.unwrap().upstream_head.is_none());

    repo.git(&["switch", "--detach"]);
    let (_, detached) = next(observer);
    let context = detached.git.unwrap();
    assert_eq!(context.head, tip);
    assert!(context.branch.is_none() && context.upstream_head.is_none());
}

#[test]
fn sha256_checkouts_report_their_github_context() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    git(root, &["init", "--object-format=sha256", "-b", "main"]);
    git(root, &["commit", "--allow-empty", "-m", "base"]);
    let head = git(root, &["rev-parse", "HEAD"]);
    git(
        root,
        &["remote", "add", "origin", "git@github.com:Me/Project.git"],
    );
    git(root, &["update-ref", "refs/remotes/origin/main", &head]);
    git(root, &["remote", "set-head", "origin", "main"]);
    let (_, work) = next(GitObserver::from_remote_default(root).unwrap());
    assert_eq!(work.git.unwrap().head, head);
}

#[test]
fn changing_the_local_choice_switches_both_fork_identity_and_default() {
    let repo = Repo::new();
    repo.write("old", "new\n");
    repo.git(&["commit", "-am", "topic"]);
    let tip = repo.git(&["rev-parse", "HEAD"]);
    repo.remote(
        "personal",
        "https://user:placeholder@github.com/Me/Project.git",
        "trunk",
        &repo.base,
    );
    repo.remote("source", "git@github.com:Team/Project.git", "stable", &tip);
    repo.git(&["branch", "--set-upstream-to=personal/trunk"]);

    let open = || GitObserver::from_remote_default(&repo.linked);
    assert!(open().is_err());
    repo.git(&["config", "--local", "substate.remote", "missing"]);
    let error = open().err().unwrap().to_string();
    assert!(error.contains("substate.remote"));
    assert!(!error.contains("placeholder"));

    repo.git(&["config", "--local", "--add", "substate.remote", "source"]);
    assert!(open().is_err());
    repo.git(&["config", "--local", "--unset-all", "substate.remote"]);
    repo.git(&["config", "--local", "substate.remote", "personal"]);
    let (observer, personal) = next(open().unwrap());
    let fork = personal.git.unwrap();
    assert_eq!(fork.slug, "me/project");
    assert_eq!(fork.upstream_head.as_ref(), Some(&repo.base));
    assert_eq!(personal.base, repo.base);
    assert!(personal.files.contains_key("old"));

    git(
        &repo.main,
        &["config", "--local", "substate.remote", "source"],
    );
    let (observer, source) = next(observer);
    let upstream = source.git.unwrap();
    assert_eq!(upstream.slug, "team/project");
    assert!(upstream.upstream_head.is_none());
    assert_eq!(source.base, tip);
    assert!(source.files.is_empty());

    repo.git(&[
        "remote",
        "set-url",
        "source",
        "ssh://git@github.com/Renamed/Project.git",
    ]);
    let (_, renamed) = next(observer);
    assert_eq!(renamed.git.unwrap().slug, "renamed/project");
    assert_eq!(renamed.base, tip);
    assert!(renamed.files.is_empty());
}

#[test]
fn reconnect_reconciles_without_consuming_any_events() {
    let repo = Repo::new();
    let mut observer = repo.observe();
    let clean = observer.rescan().unwrap();
    repo.write("old", "changed\n");
    let changed = observer.rescan().unwrap();
    assert_ne!(clean.report, changed.report);
    assert_eq!(changed.files["old"], Some(vec![lines(1, 2)]));
    // Same ranges and base, different contents. No new report.
    repo.write("old", "another change\n");
    assert_eq!(observer.rescan().unwrap(), changed);
    repo.write("old", "old\n");
    assert!(observer.rescan().unwrap().files.is_empty());
}

#[test]
fn overflow_recovers_missed_edits_and_suppresses_duplicate_reports() {
    let repo = Repo::new();
    let mut observer = repo.observe();
    assert!(observer.next_snapshot().unwrap().unwrap().files.is_empty());

    // Disconnect native events so that only the injected overflow is seen.
    let (signal, events) = change_channel();
    observer.scan.changes = events;
    repo.write("old", "new\n");
    fs::remove_file(repo.linked.join(FILE)).unwrap();
    signal.event(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
    let (mut observer, recovered) = next(observer);
    assert_eq!(recovered.files["old"], Some(vec![lines(1, 2)]));
    assert_eq!(recovered.files[FILE], Some(vec![lines(1, 8)]));

    repo.write("private", "ignored\n");
    for _ in 0..100 {
        signal.event(Ok(Event::new(EventKind::Any)));
    }
    drop(signal);
    assert_eq!(observer.next_snapshot().unwrap(), None);
}

#[test]
fn scan_failure_never_reports_a_clear_and_can_retry() {
    let repo = Repo::new();
    let mut observer = GitObserver::new(&repo.linked, "missing").unwrap();
    let err = observer.next_snapshot().unwrap_err();
    assert_eq!(err.to_string(), "git merge-base failed");
    repo.git(&["branch", "missing"]);
    repo.write("old", "edited\n");
    let (mut observer, work) = next(observer);
    assert!(work.files.contains_key("old"));
    repo.git(&["branch", "-d", "missing"]);
    assert!(observer.rescan().is_err());
    repo.git(&["branch", "missing"]);
    assert_eq!(observer.rescan().unwrap(), work);
}

#[cfg(unix)]
#[test]
fn type_changes_do_not_shift_later_hunks() {
    let repo = Repo::new();
    let data = repo.linked.join("data");
    fs::remove_file(&data).unwrap();
    std::os::unix::fs::symlink("old", data).unwrap();
    repo.write(FILE, "one\nTWO\nthree\nfour\nfive\nsix\nseven\n");
    let (_, work) = next(repo.observe());
    assert_eq!(work.files["data"], None);
    assert_eq!(work.files[FILE], Some(vec![lines(2, 3)]));
}

#[cfg(unix)]
mod live {
    use super::*;
    use crate::LiveObserver;
    use std::io;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    // Wait on the same readiness descriptor the daemon uses. Bound the wait
    // using the socket's timeout, then restore nonblocking mode.
    pub(super) fn receive(observer: &mut LiveObserver) -> io::Result<WorkingSet> {
        let socket = UnixStream::from(observer.as_fd().try_clone_to_owned()?);
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        socket.set_nonblocking(false)?;
        let result = observer.poll();
        socket.set_nonblocking(true)?;
        result?.ok_or_else(|| io::Error::other("missing ready observation"))
    }

    #[test]
    fn discover_before_selecting_a_base_or_starting_a_watch() {
        let repo = Repo::new();
        let alias = repo.linked.with_file_name("link");
        std::os::unix::fs::symlink(&repo.linked, &alias).unwrap();
        repo.git(&["remote", "add", "some", "."]);
        repo.git(&["remote", "add", "other", "."]);
        let (root, id) = crate::discover(alias.join("src")).unwrap();
        assert_eq!(root, repo.linked.canonicalize().unwrap());
        assert_eq!(id, crate::discover(&repo.main).unwrap().1);
        assert!(LiveObserver::new(&root, None, false).is_err());
        repo.git(&["config", "--local", "substate.remote", "some"]);
        let mut live = LiveObserver::new(&root, Some("main"), false).unwrap();
        assert_eq!(live.repository(), &id);
        assert_ne!(
            receive(&mut live).unwrap().report,
            crate::new_report_id().unwrap()
        );
    }

    #[test]
    fn local_scope_is_opaque_and_shared_only_by_linked_worktrees() {
        let repo = Repo::new();
        let mut primary = LiveObserver::new(&repo.main, None, false).unwrap();
        let mut linked = LiveObserver::new(repo.linked.join("src"), None, false).unwrap();
        assert_eq!(linked.root(), repo.linked.canonicalize().unwrap());
        assert_eq!(primary.repository(), linked.repository());
        let id = linked.repository().clone();
        assert!(substate_protocol::is_object_id(
            id.0.strip_prefix("local-").unwrap()
        ));
        let initial = receive(&mut linked).unwrap();
        assert_eq!(initial.base, repo.base);
        assert!(initial.git.is_none());
        assert_ne!(initial.report, receive(&mut primary).unwrap().report);
        drop(linked);
        let mut restarted = LiveObserver::new(&repo.linked, None, false).unwrap();
        assert_eq!(restarted.repository(), &id);
        assert_ne!(initial.report, receive(&mut restarted).unwrap().report);

        let clone = repo.main.with_file_name("clone");
        git(
            &repo.main,
            &["clone", "--local", ".", clone.to_str().unwrap()],
        );
        let mut independent = LiveObserver::new(&clone, None, false).unwrap();
        assert_ne!(independent.repository(), &id);
        let local = receive(&mut independent).unwrap();
        assert_eq!(local.base, repo.base);
        assert!(local.git.is_none());

        git(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                "https://private@example.invalid/team",
            ],
        );
        let (root, repository) = crate::discover(&clone).unwrap();
        assert_eq!(root, independent.root());
        assert_eq!(independent.repository(), &repository);
        assert!(!repository.0.contains("private"));
        independent.request_rescan().unwrap();
        assert!(receive(&mut independent).unwrap().git.is_none());
    }

    #[test]
    fn idle_poll_and_recovery_follow_native_events() {
        let repo = Repo::new();
        let mut observer = LiveObserver::new(&repo.linked, None, true).unwrap();
        let first = receive(&mut observer).unwrap();
        assert!(first.files.is_empty());
        assert!(!observer.last_was_recovery());
        assert!(observer.poll().unwrap().is_none());

        repo.write("other", "untracked\n");
        let changed = receive(&mut observer).unwrap();
        assert_eq!(changed.files, [("other".into(), None)].into());
        assert_ne!(first.report, changed.report);
        assert!(!observer.last_was_recovery());

        observer.request_rescan().unwrap();
        let full = receive(&mut observer).unwrap();
        assert!(observer.last_was_recovery());
        assert_eq!(full.files, changed.files);
        assert_ne!(full.report, changed.report);
        fs::remove_file(repo.linked.join("other")).unwrap();
        assert!(receive(&mut observer).unwrap().files.is_empty());
        assert!(!observer.last_was_recovery());
        assert!(observer.poll().unwrap().is_none());
    }

    #[test]
    fn reediting_one_hunk_wakes_even_when_all_reported_lines_are_unchanged() {
        let repo = Repo::new();
        repo.write(FILE, "one\nTWO\nTHREE\nfour\nfive\nsix\nSEVEN\n");
        let mut observer = LiveObserver::new(&repo.linked, None, false).unwrap();
        let first = receive(&mut observer).unwrap();
        let before = observer.fingerprints().clone();
        // Fingerprints go by the reported range, which reaches the next line.
        let disputed = lines(2, 4);
        let separate = lines(7, 8);
        let initial = before.get(&first.base, FILE, disputed).unwrap();
        let other = before.get(&first.base, FILE, separate).unwrap();
        assert!(before.get("different base", FILE, disputed).is_none());
        assert!(before.get(&first.base, "old", disputed).is_none());
        assert!(before.get(&first.base, FILE, lines(2, 2)).is_none());
        assert!(before.get(&first.base, FILE, lines(2, 7)).is_none());

        repo.write(FILE, "one\nrevised\nTHREE\nfour\nfive\nsix\nSEVEN\n");
        let second = receive(&mut observer).unwrap();
        assert_eq!(first.files, second.files);
        assert_ne!(first.report, second.report);
        assert!(!observer.last_was_recovery());
        let after = observer.fingerprints();
        let revised = after.get(&second.base, FILE, disputed).unwrap();
        assert!(initial != revised);
        assert!(after.get(&second.base, FILE, separate) == Some(other));
        assert!(before.get(&first.base, FILE, disputed) == Some(initial));

        // Staging and shifting the post-image above this hunk aren't edits to it.
        repo.git(&["add", FILE]);
        repo.write(FILE, "extra\none\nrevised\nTHREE\nfour\nfive\nsix\nSEVEN\n");
        observer.request_rescan().unwrap();
        let full = receive(&mut observer).unwrap();
        assert!(observer.last_was_recovery());
        assert!(observer.fingerprints().get(&full.base, FILE, disputed) == Some(revised));
    }

    #[test]
    fn fingerprints_are_private_to_one_observer_and_skip_unknown_changes() {
        let repo = Repo::new();
        repo.write(
            FILE,
            &format!(
                "{}\ntwo\nthree\nfour\nfive\nsix\nseven\n",
                "x".repeat(80_000)
            ),
        );
        repo.write("data", "\0binary change");
        repo.write("untracked", "new\n");
        fs::remove_file(repo.linked.join("old")).unwrap();
        let mut observer = LiveObserver::new(&repo.linked, None, true).unwrap();
        let work = receive(&mut observer).unwrap();
        let one = lines(1, 2);
        let initial = observer.fingerprints().get(&work.base, FILE, one).unwrap();
        for path in ["data", "untracked", "old"] {
            assert!(work.files.contains_key(path));
            assert!(observer.fingerprints().get(&work.base, path, one).is_none());
        }
        observer.request_rescan().unwrap();
        receive(&mut observer).unwrap();
        assert!(observer.fingerprints().get(&work.base, FILE, one) == Some(initial));
        let mut second = LiveObserver::new(&repo.linked, None, false).unwrap();
        receive(&mut second).unwrap();
        assert!(second.fingerprints().get(&work.base, FILE, one).unwrap() != initial);
    }

    #[test]
    fn live_scan_error_waits_for_a_signal_then_recovers() {
        let repo = Repo::new();
        let mut observer = LiveObserver::new(&repo.linked, Some("missing"), false).unwrap();
        assert_eq!(
            receive(&mut observer).unwrap_err().to_string(),
            "git merge-base failed"
        );
        assert!(observer.poll().unwrap().is_none());
        repo.git(&["branch", "missing"]);
        let recovered = receive(&mut observer).unwrap();
        assert_eq!(recovered.base, repo.base);
        assert!(observer.last_was_recovery());
    }

    #[test]
    fn reading_git_does_not_invalidate_the_scan() {
        let repo = Repo::new();
        let mut observer = repo.observe();
        let (tx, events) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(tx).unwrap();
        for dir in [&repo.linked, &observer.scan.checkout.common_dir] {
            watcher.watch(dir, RecursiveMode::Recursive).unwrap();
        }
        // Events arrive in order but at any time, so a file written on each
        // side of the scan bounds what it caused, however late that is told.
        let until = |name: &str| {
            repo.write(name, "");
            let mut before = vec![];
            loop {
                let event: Event = events.recv_timeout(LATE).unwrap().unwrap();
                if event.paths.iter().any(|path| path.ends_with(name)) {
                    return before;
                }
                before.push(event);
            }
        };
        until("begun");
        observer.rescan().unwrap();
        let mut caused = until("done");
        caused.retain(|event| {
            !is_read(event)
                && !event.need_rescan()
                && !event.paths.iter().any(|path| path.ends_with("begun"))
        });
        assert_eq!(caused, []);
    }
}
