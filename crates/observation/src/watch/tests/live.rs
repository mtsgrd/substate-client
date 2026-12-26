//! The observer the daemon waits on, by the descriptor it waits on.
use super::{Checkout, FILE, Repo, edited, files, is_read, lines};
use crate::{HunkFingerprint, LiveObserver, discover};
use notify::{Event, RecursiveMode, Watcher};
use std::io;
use std::os::fd::AsFd;
use std::os::unix::{fs::symlink, net::UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;
use substate_protocol::{WorkingSet, is_object_id};

/// A loaded computer can tell of a file seconds after it changed.
const LATE: Duration = Duration::from_secs(30);

// Wait on the same readiness descriptor the daemon uses. Bound the wait
// using the socket's timeout, then restore nonblocking mode.
fn receive(observer: &mut LiveObserver) -> io::Result<WorkingSet> {
    let socket = UnixStream::from(observer.as_fd().try_clone_to_owned()?);
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    socket.set_nonblocking(false)?;
    let result = observer.poll();
    socket.set_nonblocking(true)?;
    result?.ok_or_else(|| io::Error::other("missing ready observation"))
}

/// The next report, and whether it makes up for changes missed.
pub(super) fn next(observer: &mut LiveObserver) -> (WorkingSet, bool) {
    let work = receive(observer).unwrap();
    (work, observer.last_was_recovery())
}

fn rescan(observer: &mut LiveObserver) -> (WorkingSet, bool) {
    observer.request_rescan().unwrap();
    next(observer)
}

/// A live watch that has given its first report.
pub(super) fn live(
    checkout: &(impl Checkout + ?Sized),
    untracked: bool,
) -> (LiveObserver, WorkingSet) {
    let mut observer = LiveObserver::new(checkout.root(), None, untracked).unwrap();
    let (work, _) = next(&mut observer);
    (observer, work)
}

#[test]
fn discovery_finds_the_checkout_through_a_link_and_a_folder() {
    let repo = Repo::new();
    let alias = repo.linked.with_file_name("link");
    symlink(&repo.linked, &alias).unwrap();
    let (root, id) = discover(alias.join("src")).unwrap();
    assert_eq!(root, repo.linked.canonicalize().unwrap());
    assert_eq!(id, discover(&repo.main).unwrap().1);
}

#[test]
fn a_named_base_still_needs_the_choice_of_a_remote() {
    let repo = Repo::new();
    repo.git("remote add some .\nremote add other .");
    let refused = LiveObserver::new(&repo.linked, None, false);
    repo.git("config --local substate.remote some");
    let live = LiveObserver::new(&repo.linked, Some("main"), false).unwrap();
    assert!(refused.is_err());
    assert_eq!(live.repository(), &discover(&repo.linked).unwrap().1);
}

#[test]
fn linked_worktrees_share_an_opaque_id_but_no_report() {
    let repo = Repo::new();
    let (primary, first) = live(&*repo.main, false);
    let (linked, second) = live(&*repo.linked.join("src"), false);
    assert_eq!(linked.root(), repo.linked.canonicalize().unwrap());
    assert_eq!(primary.repository(), linked.repository());
    assert!(is_object_id(
        linked.repository().0.strip_prefix("local-").unwrap()
    ));
    assert_eq!((&second.base, &second.git), (&repo.base, &None));
    assert_ne!(first.report, second.report);
}

#[test]
fn a_restarted_watch_keeps_the_id_and_draws_a_new_report() {
    let repo = Repo::new();
    let (id, before) = {
        let (observer, work) = live(&repo, false);
        (observer.repository().clone(), work)
    };
    let (restarted, after) = live(&repo, false);
    assert_eq!(restarted.repository(), &id);
    assert_ne!(before.report, after.report);
}

/// A clone of the repository, whose origin is that repository's folder.
fn cloned(repo: &Repo) -> PathBuf {
    repo.main.git("clone --local . ../clone");
    repo.main.with_file_name("clone")
}

#[test]
fn a_local_clone_has_an_id_of_its_own_and_no_git_context() {
    let repo = Repo::new();
    let (independent, work) = live(&*cloned(&repo), false);
    assert_ne!(independent.repository(), &discover(&repo.main).unwrap().1);
    assert_eq!((&work.base, &work.git), (&repo.base, &None));
}

#[test]
fn a_remote_that_is_not_githubs_changes_no_id_and_is_not_named() {
    let repo = Repo::new();
    let clone = cloned(&repo);
    let (mut observer, _) = live(&*clone, false);
    clone.git("remote set-url origin https://private@example.invalid/team");
    let (root, id) = discover(&clone).unwrap();
    assert_eq!(
        (root.as_path(), &id),
        (observer.root(), observer.repository())
    );
    assert!(!id.0.contains("private"));
    assert!(rescan(&mut observer).0.git.is_none());
}

#[test]
fn an_idle_watch_has_nothing_to_give() {
    let repo = Repo::new();
    let mut observer = LiveObserver::new(&repo.linked, None, true).unwrap();
    let (first, recovery) = next(&mut observer);
    assert_eq!((first.files, recovery), (files([]), false));
    assert!(observer.poll().unwrap().is_none());
}

#[test]
fn only_a_requested_rescan_counts_as_a_recovery() {
    let repo = Repo::new();
    let (mut observer, first) = live(&repo, true);
    repo.write("other", "untracked\n");
    let (changed, by_event) = next(&mut observer);
    let (full, by_request) = rescan(&mut observer);
    assert_eq!(
        (&changed.files, by_event),
        (&files([("other", "?")]), false)
    );
    assert_eq!((&full.files, by_request), (&changed.files, true));
    assert!(first.report != changed.report && changed.report != full.report);
}

#[test]
fn an_event_after_a_recovery_is_an_ordinary_change() {
    let repo = Repo::new();
    repo.write("other", "untracked\n");
    let (mut observer, _) = live(&repo, true);
    rescan(&mut observer);
    repo.delete("other");
    let (cleared, recovery) = next(&mut observer);
    assert_eq!((cleared.files, recovery), (files([]), false));
    assert!(observer.poll().unwrap().is_none());
}

/// Two hunks: the fingerprints go by the reported range, which reaches the
/// next line.
const TWO_HUNKS: [(&str, &str); 3] = [("two", "TWO"), ("three", "THREE"), ("seven", "SEVEN")];

/// The fingerprints of those hunks.
fn hunks(observer: &LiveObserver, work: &WorkingSet) -> [HunkFingerprint; 2] {
    [lines(2, 4), lines(7, 8)]
        .map(|hunk| observer.fingerprints().get(&work.base, FILE, hunk).unwrap())
}

/// A live watch on a checkout with those hunks staged.
fn watched_hunks() -> (Repo, LiveObserver, WorkingSet) {
    let repo = Repo::new();
    repo.stage(FILE, &edited(&TWO_HUNKS));
    let (observer, work) = live(&repo, false);
    (repo, observer, work)
}

#[test]
fn a_hunk_is_found_only_by_its_own_base_path_and_range() {
    let (_repo, observer, work) = watched_hunks();
    hunks(&observer, &work);
    for (base, path, range) in [
        ("different base", FILE, lines(2, 4)),
        (&work.base, "old", lines(2, 4)),
        (&work.base, FILE, lines(2, 2)),
        (&work.base, FILE, lines(2, 7)),
    ] {
        assert!(observer.fingerprints().get(base, path, range).is_none());
    }
}

#[test]
fn reediting_one_hunk_wakes_even_when_all_reported_lines_are_unchanged() {
    let (repo, mut observer, first) = watched_hunks();
    let [disputed, separate] = hunks(&observer, &first);
    repo.write(FILE, &edited(&TWO_HUNKS).replace("TWO", "revised"));
    let (second, recovery) = next(&mut observer);
    let [revised, same] = hunks(&observer, &second);
    assert!(first.files == second.files && first.report != second.report && !recovery);
    assert!(disputed != revised && separate == same);
}

#[test]
fn staging_and_shifting_a_hunk_are_no_edits_to_it() {
    let repo = Repo::new();
    repo.write(FILE, &edited(&TWO_HUNKS));
    let (mut observer, before) = live(&repo, false);
    let [initial, _] = hunks(&observer, &before);
    repo.git("add src");
    repo.write(FILE, &format!("extra\n{}", edited(&TWO_HUNKS)));
    let (after, _) = rescan(&mut observer);
    assert!(hunks(&observer, &after)[0] == initial);
}

#[test]
fn a_long_lines_fingerprint_is_private_to_one_observer() {
    let repo = Repo::new();
    repo.write(FILE, &edited(&[("one", &"x".repeat(80_000))]));
    let print = |observer: &LiveObserver| {
        observer
            .fingerprints()
            .get(&repo.base, FILE, lines(1, 2))
            .unwrap()
    };
    let ((mut observer, _), (other, _)) = (live(&repo, false), live(&repo, false));
    let initial = print(&observer);
    rescan(&mut observer);
    assert!(print(&observer) == initial);
    assert!(print(&other) != initial);
}

#[test]
fn a_change_with_no_lines_to_compare_has_no_fingerprint() {
    let repo = Repo::new();
    repo.write("data", "\0binary change");
    repo.write("untracked", "new\n");
    repo.delete("old");
    let (observer, work) = live(&repo, true);
    assert_eq!(
        work.files,
        files([("data", "?"), ("untracked", "?"), ("old", "1-2")])
    );
    for path in work.files.keys() {
        assert!(
            observer
                .fingerprints()
                .get(&work.base, path, lines(1, 2))
                .is_none()
        );
    }
}

#[test]
fn live_scan_error_waits_for_a_signal_then_recovers() {
    let repo = Repo::new();
    let mut observer = LiveObserver::new(&repo.linked, Some("missing"), false).unwrap();
    let error = receive(&mut observer).unwrap_err();
    let idle = observer.poll().unwrap();
    repo.git("branch missing");
    let (recovered, recovery) = next(&mut observer);
    assert_eq!(
        (error.to_string().as_str(), idle),
        ("git merge-base failed", None)
    );
    assert_eq!((recovered.base, recovery), (repo.base.clone(), true));
}

/// Write a file and return the events told before its own. They arrive in
/// order but at any time, so a file written on each side of a scan bounds
/// what it caused, however late that is told.
fn until(repo: &Repo, events: &Receiver<notify::Result<Event>>, name: &str) -> Vec<Event> {
    repo.write(name, "");
    let next = || events.recv_timeout(LATE).unwrap().unwrap();
    std::iter::repeat_with(next)
        .take_while(|event| !event.paths.iter().any(|path| path.ends_with(name)))
        .collect()
}

/// Every event told of in these folders while the watcher is kept.
fn events_in(dirs: [&Path; 2]) -> (notify::RecommendedWatcher, Receiver<notify::Result<Event>>) {
    let (tx, events) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(tx).unwrap();
    for dir in dirs {
        watcher.watch(dir, RecursiveMode::Recursive).unwrap();
    }
    (watcher, events)
}

#[test]
fn reading_git_does_not_invalidate_the_scan() {
    let repo = Repo::new();
    let mut watch = repo.watch();
    let (_watcher, events) = events_in([&repo.linked, &watch.observer().scan.checkout.common_dir]);
    until(&repo, &events, "begun");
    watch.scan();
    let mut caused = until(&repo, &events, "done");
    caused.retain(|event| {
        let begun = event.paths.iter().any(|path| path.ends_with("begun"));
        !is_read(event) && !event.need_rescan() && !begun
    });
    assert_eq!(caused, []);
}
