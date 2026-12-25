//! `substate comment` writes, judges and settles a comment on code, and
//! `substate comments` lists them. Git here says which commit the lines are
//! from, so that they are found wherever that code goes; the service only
//! hears of the lines and the commit.
use crate::{HELP, git_setup, registration};
use std::io::{self, Write};
use std::path::Path;
use substate_client::output::comments::{Said, listed};
use substate_client::remote::Remote;
use substate_observation::{Place, anchor, follow, place};
use substate_protocol::comments::{
    Comment, Fate, Heard, MAX_COMMENTS, Operation, ROOT, Until, Verdict,
};
use substate_protocol::{Lines, SessionId};

/// The comments one listing prints.
const LISTED: usize = 50;
/// Heard this often with no word that it helped, a comment is worth a look.
const UNPROVEN: u32 = 5;

struct Service {
    remote: Remote,
    id: SessionId,
    root: std::path::PathBuf,
}

impl Service {
    fn open(session: &str) -> io::Result<Self> {
        let (root, _) = git_setup::checkout()?;
        let (remote, id) = registration::connect(session, "comments")?;
        Ok(Self { remote, id, root })
    }

    fn ask(&self, operation: Operation) -> io::Result<Vec<Comment>> {
        let full = matches!(operation, Operation::Write { .. });
        self.remote.comments(&self.id, operation).map_err(|error| {
            if full && error == substate_client::remote::CONFLICT {
                io::Error::other(format!(
                    "not written: the session has ended, or this repository has {MAX_COMMENTS} comments. Delete some that substate comments --review lists"
                ))
            } else {
                io::Error::other(error)
            }
        })
    }

    /// The comment with this number.
    fn one(&self, id: u64) -> io::Result<Comment> {
        let all = self.ask(Operation::List { path: None })?;
        all.into_iter()
            .find(|c| c.id == id)
            .ok_or_else(|| missing(id))
    }

    /// A comment as it stands in this worktree.
    fn stands<'a>(&self, comment: &'a Comment) -> Said<'a> {
        let place = comment
            .anchor
            .as_ref()
            .map(|at| place(&self.root, &comment.path, at, None));
        Said {
            comment,
            lines: match place {
                Some(Place::Lines(lines)) => Some(lines),
                _ => None,
            },
            changing: false,
            earlier: place == Some(Place::Changed),
        }
    }
}

fn missing(id: u64) -> io::Error {
    io::Error::other(format!(
        "there is no comment c{id}: it was deleted, or it is in another repository"
    ))
}

/// `c41`, as wakes and listings name a comment.
fn number(target: &str) -> Option<u64> {
    target.strip_prefix('c')?.parse().ok()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The words `cli` makes of a comment command, without its session.
pub(super) fn comment(words: &[&str], session: &str) -> io::Result<()> {
    let [target, action @ ..] = words else {
        return Err(io::Error::other(HELP));
    };
    let Some(id) = number(target) else {
        return write(target, action, session);
    };
    let judge = |verdict, text: Option<&str>| Operation::Feedback {
        id,
        verdict,
        text: text.map(str::to_owned),
    };
    let operation = match action {
        [] => {
            let service = Service::open(session)?;
            let comment = service.one(id)?;
            return show(&service, &[(&comment, None)]);
        }
        ["--helped", why] => judge(Verdict::Helped, Some(why)),
        ["--wrong", truth] => judge(Verdict::Wrong, Some(truth)),
        ["--unneeded"] => judge(Verdict::Unneeded, None),
        ["--delete"] => Operation::Settle {
            id,
            fate: Fate::Delete,
        },
        ["--keep"] => return settle(id, None, session),
        ["--rewrite", text] => return settle(id, Some(text), session),
        _ => {
            return Err(io::Error::other(format!(
                "say what becomes of c{id}: --keep, --rewrite \"TEXT\" or --delete, or whether it helped: --helped \"why\", --unneeded or --wrong \"what is true\""
            )));
        }
    };
    operation.validate().map_err(io::Error::other)?;
    let deletes = matches!(operation, Operation::Settle { .. });
    let answer = Service::open(session)?.ask(operation)?;
    let comment = answer.first().ok_or_else(|| missing(id))?;
    let mut out = io::stdout();
    if !deletes {
        writeln!(out, "Noted for c{id}.")
    } else if waits(comment) {
        writeln!(out, "c{id} goes when your branch lands.")
    } else {
        writeln!(out, "Deleted c{id}.")
    }
}

/// Whether what the session decided waits for its branch to land.
fn waits(comment: &Comment) -> bool {
    comment.mine.is_some_and(|mine| mine.settled)
}

/// Keep a comment on what its lines became, or say it anew there.
fn settle(id: u64, text: Option<&str>, session: &str) -> io::Result<()> {
    let service = Service::open(session)?;
    let comment = service.one(id)?;
    let anchor = match &comment.anchor {
        None => None,
        Some(old) => match follow(&service.root, &comment.path, old) {
            None => None,
            Some(lines) => Some(anchor(&service.root, &comment.path, lines).ok_or_else(|| {
                io::Error::other(format!(
                    "commit your changes to {} first, so that c{id} can follow its lines",
                    comment.path
                ))
            })?),
        },
    };
    let fate = match text {
        None => Fate::Keep { anchor },
        Some(text) => Fate::Rewrite {
            text: text.to_owned(),
            anchor,
        },
    };
    let operation = Operation::Settle { id, fate };
    operation.validate().map_err(io::Error::other)?;
    let answer = service.ask(operation)?;
    let comment = answer.first().ok_or_else(|| missing(id))?;
    let what = if text.is_some() { "rewritten" } else { "kept" };
    let when = if waits(comment) {
        " when your branch lands"
    } else {
        ""
    };
    writeln!(io::stdout(), "c{id} is {what}{when}.")
}

/// `PATH`, `PATH:LINE` or `PATH:START-END`.
fn target(target: &str) -> io::Result<(&str, Option<Lines>)> {
    let Some((path, range)) = target
        .rsplit_once(':')
        .filter(|(_, range)| range.starts_with(|c: char| c.is_ascii_digit()))
    else {
        return Ok((target, None));
    };
    let (start, end) = range.split_once('-').unwrap_or((range, range));
    let line = |text: &str| {
        text.parse()
            .map_err(|_| io::Error::other("lines are PATH:START-END, counted from 1"))
    };
    let lines = Lines {
        start: line(start)?,
        end: line(end)?,
    };
    if lines.start > lines.end {
        return Err(io::Error::other("lines are PATH:START-END, counted from 1"));
    }
    Ok((path, Some(lines)))
}

/// A path as comments name it: from the repository's root, a directory
/// with a slash at its end.
fn named(root: &Path, path: &str) -> io::Result<String> {
    let path = path.strip_prefix(ROOT).unwrap_or(path);
    if matches!(path, "" | ".") {
        return Ok(ROOT.into());
    }
    let bare = path.strip_suffix('/').unwrap_or(path);
    substate_protocol::validate_path(bare).map_err(|_| {
        io::Error::other("name a path from the repository's root, such as src/auth.ts or src/")
    })?;
    Ok(if root.join(bare).is_dir() {
        format!("{bare}/")
    } else {
        path.to_owned()
    })
}

fn until(value: &str) -> io::Result<Until> {
    if value == "landed" {
        return Ok(Until::Landed);
    }
    value
        .strip_suffix('d')
        .and_then(|days| days.parse().ok())
        .map(Until::Days)
        .ok_or_else(|| io::Error::other("--until takes landed, or a number of days such as 7d"))
}

fn write(place: &str, action: &[&str], session: &str) -> io::Result<()> {
    let (text, until) = match action {
        ["--write", text] => (text, Until::Deleted),
        ["--write", text, "--until", value] => (text, until(value)?),
        [] => {
            return Err(io::Error::other(format!(
                "say what to write on {place}. To read what is there: substate comments {place}"
            )));
        }
        _ => return Err(io::Error::other("only a comment, such as c41, takes that")),
    };
    let service = Service::open(session)?;
    let (path, lines) = target(place)?;
    let path = named(&service.root, path)?;
    if path != ROOT && !service.root.join(&path).exists() {
        return Err(io::Error::other(format!(
            "{path} isn't in this worktree. Name a path from the repository's root"
        )));
    }
    if let Some(lines) = lines {
        let has = std::fs::read(service.root.join(&path))
            .map_err(|_| io::Error::other("a directory has no lines"))?
            .split_inclusive(|b| *b == b'\n')
            .count();
        if usize::try_from(lines.end.get()).is_ok_and(|end| end > has) {
            return Err(io::Error::other(format!("{path} has {has} lines")));
        }
    }
    let at = lines.and_then(|lines| anchor(&service.root, &path, lines));
    let uncommitted = lines.is_some() && at.is_none();
    let operation = Operation::Write {
        path: path.clone(),
        anchor: at,
        text: (*text).to_owned(),
        until,
    };
    operation.validate().map_err(io::Error::other)?;
    let written = service.ask(operation)?;
    let id = written.first().ok_or_else(|| io::Error::other(HELP))?.id;
    let mut out = io::stdout();
    writeln!(
        out,
        "Wrote c{id} on {}.",
        if uncommitted { &path } else { place }
    )?;
    if uncommitted {
        writeln!(
            out,
            "It is on the whole file: those lines aren't committed yet. To put it on them, commit, then delete c{id} and write it again."
        )?;
    }
    Ok(())
}

/// `substate comments`: what is on, inside and above a path, or what is
/// worth a look with `--review`.
pub(super) fn list(words: &[&str], session: &str) -> io::Result<()> {
    let service = Service::open(session)?;
    let path = match words {
        [] | ["--review"] => None,
        [path] => Some(named(&service.root, target(path)?.0)?),
        _ => return Err(io::Error::other(HELP)),
    };
    let comments = service.ask(Operation::List { path })?;
    if words == ["--review"] {
        let found: Vec<_> = comments
            .iter()
            .filter_map(|c| Some((c, Some(review(&service, c)?))))
            .collect();
        if found.is_empty() {
            return writeln!(io::stdout(), "Nothing to review.");
        }
        return show(&service, &found);
    }
    if comments.is_empty() {
        return writeln!(io::stdout(), "No comments.");
    }
    let found: Vec<_> = comments.iter().map(|c| (c, None)).collect();
    show(&service, &found)?;
    // Read here, they are not told again.
    let heard = comments
        .iter()
        .take(LISTED)
        .filter(|c| !c.own)
        .map(|c| Heard {
            id: c.id,
            version: c.version,
            lines: true,
            asked: false,
        })
        .collect();
    service.ask(Operation::Near {
        paths: vec![],
        heard,
    })?;
    Ok(())
}

/// Why a comment is worth a look, if it is.
fn review(service: &Service, comment: &Comment) -> Option<&'static str> {
    if comment.disputed.is_some() {
        // The listing says so already.
        return Some("Rewrite it or delete it.");
    }
    if comment.path != ROOT && !service.root.join(&comment.path).exists() {
        return Some("Its path is gone: delete it, or write it where the code went.");
    }
    if service.stands(comment).earlier {
        return Some("Keep it, rewrite it or delete it.");
    }
    (comment.heard >= UNPROVEN && comment.helped == 0)
        .then_some("No one has said it helped: is it worth its place?")
}

fn show(service: &Service, comments: &[(&Comment, Option<&str>)]) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let now = now();
    for (comment, note) in comments.iter().take(LISTED) {
        write!(out, "{}", listed(&service.stands(comment), now, *note))?;
    }
    if let Some(more) = comments.len().checked_sub(LISTED).filter(|n| *n > 0) {
        writeln!(out, "{more} more. Name a path to narrow them.")?;
    }
    Ok(())
}

#[test]
fn a_target_is_a_path_and_maybe_its_lines() {
    use substate_testkit::lines;
    for (text, expected) in [
        ("src/a.ts:3-9", ("src/a.ts", Some(lines(3..=9)))),
        ("src/a.ts:3", ("src/a.ts", Some(lines(3..=3)))),
        ("src/a:b.ts", ("src/a:b.ts", None)),
    ] {
        assert_eq!(target(text).unwrap(), expected);
    }
    assert!(target("src/a.ts:9-3").is_err() && target("src/a.ts:0").is_err());
}

#[test]
fn a_comment_is_named_by_its_number() {
    assert_eq!(["c41", "config"].map(number), [Some(41), None]);
}

#[test]
fn a_comment_stays_for_days_or_until_its_branch_lands() {
    assert_eq!(until("7d").unwrap(), Until::Days(7));
    assert_eq!(until("landed").unwrap(), Until::Landed);
    assert!(until("7").is_err());
}
