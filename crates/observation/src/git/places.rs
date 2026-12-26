//! Where the lines a comment is about are now. A comment names them as they
//! were at a commit, since commits are all that leaves this computer.
use super::bases::{changes, last_change, map};
use super::default_base;
use super::runs::contains;
use std::path::Path;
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
    if contains(root, &anchor.commit, now.unwrap_or("HEAD")) == Some(true) {
        Place::Changed
    } else {
        Place::Unknown
    }
}

/// The worktree's `lines` of `path` as a commit others can compare with:
/// one on the default branch where these lines are unchanged since, or this
/// branch's own. None while they are not committed.
pub fn anchor(root: &Path, path: &str, lines: Lines) -> Option<Anchor> {
    let base = default_base(root, "HEAD");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Checkout, FILE, ORIGINAL, Repo, edited, lines};

    /// Where a comment on lines 3 and 4 is once the file reads as `text`.
    fn moved(text: &str) -> (Place, Option<Lines>) {
        let repo = Repo::new();
        let at = anchor(&repo.linked, FILE, lines(3, 4)).unwrap();
        repo.write(FILE, text);
        (
            place(&repo.linked, FILE, &at, None),
            follow(&repo.linked, FILE, &at),
        )
    }

    #[test]
    fn lines_follow_what_moves_them_and_say_when_they_change() {
        let (pushed_down, rewritten) = (lines(5, 6), lines(3, 5));
        for (text, expected) in [
            (
                format!("zero\nhalf\n{ORIGINAL}"),
                (Place::Lines(pushed_down), Some(pushed_down)),
            ),
            (
                edited(&[("four", "FOUR\n4.5")]),
                (Place::Changed, Some(rewritten)),
            ),
            (edited(&[("three\nfour\n", "")]), (Place::Changed, None)),
        ] {
            assert_eq!(moved(&text), expected);
        }
    }

    #[test]
    fn an_anchor_names_committed_lines_wherever_they_are_now() {
        let repo = Repo::new();
        let at = anchor(&repo.linked, FILE, lines(3, 4)).unwrap();
        repo.write(FILE, &format!("zero\nhalf\n{ORIGINAL}"));
        assert_eq!(at.lines, lines(3, 4));
        assert_eq!(anchor(&repo.linked, FILE, lines(5, 6)), Some(at));
        assert_eq!(anchor(&repo.linked, FILE, lines(1, 3)), None, "uncommitted");
    }

    /// A comment on a line that only topic has changed.
    fn on_topic() -> (Repo, Anchor) {
        let repo = Repo::new();
        repo.save(FILE, &edited(&[("three", "THREE")]));
        let at = anchor(&repo.linked, FILE, lines(3, 3)).unwrap();
        (repo, at)
    }

    #[test]
    fn a_branchs_own_lines_are_unknown_where_it_has_not_landed() {
        let (repo, at) = on_topic();
        let on = |now| place(&repo.linked, FILE, &at, Some(now));
        assert_eq!(
            [on("main"), on("HEAD")],
            [Place::Unknown, Place::Lines(lines(3, 3))]
        );
    }

    #[test]
    fn lines_landed_by_a_squash_are_found_though_their_commit_is_in_no_history() {
        let (repo, at) = on_topic();
        repo.main.git("merge --squash topic\ncommit -m squashed");
        let now = place(&repo.linked, FILE, &at, Some("main"));
        assert_eq!(now, Place::Lines(lines(3, 3)));
    }

    #[test]
    fn a_commit_this_checkout_lacks_leaves_its_lines_unknown() {
        let (repo, at) = on_topic();
        let elsewhere = Anchor {
            commit: "a".repeat(40),
            ..at
        };
        assert_eq!(place(&repo.linked, FILE, &elsewhere, None), Place::Unknown);
    }
}
