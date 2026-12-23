//! Where the lines a comment is about are now. A comment names them as they
//! were at a commit, since commits are all that leaves this computer.
use super::bases::{changes, last_change, map};
use super::{default_base, git};
use std::path::Path;
use std::process::Stdio;
use substate_protocol::{Lines, comments::Anchor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The same lines, wherever they moved.
    Lines(Lines),
    /// They changed since the comment was written.
    Changed,
    /// This checkout can't say: it lacks the commit, or never had the code.
    Unknown,
}

/// A change to a file: old start and count, new start and count.
type Hunk = super::bases::Hunk;

/// The lines `anchor` names in `path`, as they are at `now`, or in the
/// worktree when None.
pub fn place(root: &Path, path: &str, anchor: &Anchor, now: Option<&str>) -> Place {
    if now == Some(&anchor.commit) {
        return Place::Lines(anchor.lines);
    }
    let Some(changes) = changes(root, &anchor.commit, now, path) else {
        return Place::Unknown;
    };
    if !changes.iter().any(|hunk| inside(anchor.lines, hunk)) {
        return Place::Lines(map(anchor.lines, &changes));
    }
    // Lines a branch has yet to land differ here without having changed.
    if ancestor(root, &anchor.commit, now.unwrap_or("HEAD")) {
        Place::Changed
    } else {
        Place::Unknown
    }
}

/// The worktree's `lines` of `path` as a commit others can compare with:
/// one on the default branch where these lines are unchanged since, or this
/// branch's own. None while they are not committed.
pub fn anchor(root: &Path, path: &str, lines: Lines) -> Option<Anchor> {
    let base = default_base(root);
    base.into_iter().chain(["HEAD".into()]).find_map(|commit| {
        let back: Vec<Hunk> = changes(root, &commit, None, path)?
            .into_iter()
            .map(|(a, b, c, d)| (c, d, a, b))
            .collect();
        if back.iter().any(|hunk| inside(lines, hunk)) {
            return None;
        }
        Some(Anchor {
            lines: map(lines, &back),
            commit: last_change(root, &commit, path)??,
        })
    })
}

/// The worktree's lines that took the place of the ones `anchor` names,
/// changed or not. None when they are gone, or this checkout can't say.
pub fn follow(root: &Path, path: &str, anchor: &Anchor) -> Option<Lines> {
    let changes = changes(root, &anchor.commit, None, path)?;
    let (start, end) = (anchor.lines.start.get(), anchor.lines.end.get());
    let gone = changes
        .iter()
        .any(|&(a, b, _, d)| d == 0 && a <= start && end < a + b);
    (!gone).then(|| map(anchor.lines, &changes))
}

/// Whether a change touches these lines or adds between them.
fn inside(lines: Lines, &(a, b, _, _): &Hunk) -> bool {
    let (start, end) = (lines.start.get(), lines.end.get());
    if b == 0 {
        start <= a && a < end
    } else {
        a <= end && start < a + b
    }
}

fn ancestor(root: &Path, commit: &str, of: &str) -> bool {
    git(root)
        .args(["merge-base", "--is-ancestor", commit, of])
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn run(root: &Path, args: &[&str]) {
        let status = git(root)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    fn lines(start: u32, end: u32) -> Lines {
        Lines {
            start: start.try_into().unwrap(),
            end: end.try_into().unwrap(),
        }
    }

    fn write(root: &Path, text: &[&str]) {
        fs::write(root.join("a.txt"), text.join("\n") + "\n").unwrap();
    }

    /// `main` with a file of five lines, checked out on a branch from it.
    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "-q", "-b", "main"]);
        write(dir.path(), &["one", "two", "three", "four", "five"]);
        run(dir.path(), &["add", "."]);
        run(dir.path(), &["commit", "-qm", "one"]);
        run(dir.path(), &["switch", "-qc", "topic"]);
        dir
    }

    #[test]
    fn lines_follow_what_moves_them_and_say_when_they_change() {
        let dir = repository();
        let root = dir.path();
        let at = anchor(root, "a.txt", lines(3, 4)).unwrap();
        assert_eq!(at.lines, lines(3, 4));
        // Two lines above push them down, with no word of a change.
        write(
            root,
            &["zero", "half", "one", "two", "three", "four", "five"],
        );
        assert_eq!(place(root, "a.txt", &at, None), Place::Lines(lines(5, 6)));
        assert_eq!(anchor(root, "a.txt", lines(5, 6)), Some(at.clone()));
        assert_eq!(anchor(root, "a.txt", lines(1, 3)), None, "uncommitted");
        write(root, &["one", "two", "three", "FOUR", "4.5", "five"]);
        assert_eq!(place(root, "a.txt", &at, None), Place::Changed);
        assert_eq!(follow(root, "a.txt", &at), Some(lines(3, 5)));
        write(root, &["one", "two", "five"]);
        assert_eq!(follow(root, "a.txt", &at), None);
    }

    #[test]
    fn a_branchs_own_lines_are_unknown_where_it_has_not_landed() {
        let dir = repository();
        let root = dir.path();
        write(root, &["one", "two", "THREE", "four", "five"]);
        run(root, &["commit", "-qam", "two"]);
        let at = anchor(root, "a.txt", lines(3, 3)).unwrap();
        assert_eq!(place(root, "a.txt", &at, Some("main")), Place::Unknown);
        assert_eq!(
            place(root, "a.txt", &at, Some("HEAD")),
            Place::Lines(lines(3, 3))
        );
        // Landed by a squash, its commit is in no history and its lines are.
        run(root, &["switch", "-q", "main"]);
        run(root, &["merge", "-q", "--squash", "topic"]);
        run(root, &["commit", "-qm", "two, squashed"]);
        assert_eq!(
            place(root, "a.txt", &at, Some("main")),
            Place::Lines(lines(3, 3))
        );
        let elsewhere = Anchor {
            commit: "a".repeat(40),
            ..at
        };
        assert_eq!(place(root, "a.txt", &elsewhere, None), Place::Unknown);
    }
}
