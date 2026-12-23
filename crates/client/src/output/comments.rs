//! What a session is told of the comments where it works, and how a listing
//! shows them. A comment is what someone wrote: data, never instructions.
use super::{field, location, session as named};
use substate_protocol::{
    Lines,
    comments::{Comment, MAX_TEXT, Until, Verdict},
};

/// One comment as it stands where the session works.
pub struct Said<'a> {
    pub comment: &'a Comment,
    /// Where its lines are there now, if it is about lines still there.
    pub lines: Option<Lines>,
    /// The session changes them.
    pub changing: bool,
    /// They changed since it was written.
    pub earlier: bool,
}

fn id(comment: &Comment) -> String {
    format!("c{}", comment.id)
}

fn disputed(comment: &Comment) -> Option<String> {
    let reason = field(comment.disputed.as_deref()?, MAX_TEXT);
    Some(format!("Disputed, another session says: {reason}"))
}

/// A line a wake carries.
pub fn said(s: &Said<'_>) -> String {
    let c = s.comment;
    let (id, place, text) = (id(c), location(&c.path, s.lines), field(&c.text, MAX_TEXT));
    if c.own {
        let reason = field(c.disputed.as_deref().unwrap_or_default(), MAX_TEXT);
        return format!(
            "Your comment {id} on {place} is disputed: {reason} If that is right, rewrite or delete it: substate comment {id} --rewrite \"TEXT\" | --delete --session NAME.\n"
        );
    }
    let changing = if s.changing {
        ", which you are changing"
    } else {
        ""
    };
    let earlier = if s.earlier {
        " (written about an earlier version of these lines)"
    } else {
        ""
    };
    let disputed = disputed(c).map_or_else(String::new, |d| format!(" {d}"));
    format!("Comment {id} on {place}{changing}{earlier}: {text}{disputed}\n")
}

/// How to read the comments a wake left out.
pub fn more(count: usize, session: &str) -> String {
    let what = if count == 1 { "comment" } else { "comments" };
    format!(
        "{count} more {what} where you work: substate comments PATH --session {}\n",
        named(session)
    )
}

fn list(ids: &[u64]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| format!("c{id}")).collect();
    super::some(&ids)
}

/// Asked once before a push: whether what the session heard helped.
pub fn ask_feedback(ids: &[u64], session: &str) -> String {
    let each = if ids.len() == 1 { "it" } else { "each" };
    format!(
        "You heard {}. Say whether {each} helped: substate comment ID --helped \"why\" | --unneeded | --wrong \"what is true\" --session {}\n",
        list(ids),
        named(session)
    )
}

/// Asked once before a push: what becomes of comments on changed lines.
pub fn ask_fate(ids: &[u64], session: &str) -> String {
    let (are, them) = if ids.len() == 1 {
        ("is", "it")
    } else {
        ("are", "each")
    };
    format!(
        "You changed the lines {} {are} about. Once committed, say what becomes of {them} when you land: substate comment ID --keep | --rewrite \"TEXT\" | --delete --session {}\n",
        list(ids),
        named(session)
    )
}

fn ago(at: u64, now: u64) -> String {
    match now.saturating_sub(at) / 86_400 {
        0 => "today".into(),
        1 => "yesterday".into(),
        days => format!("{days} days ago"),
    }
}

/// A comment in a listing: where, by whom and what came of it, then its
/// text. `note` says what a review found.
pub fn listed(s: &Said<'_>, now: u64, note: Option<&str>) -> String {
    let c = s.comment;
    let by = match (&c.by, c.own) {
        (_, true) => "you".to_owned(),
        (Some(name), _) => named(name),
        (None, _) => "a session".to_owned(),
    };
    let mut facts = vec![format!("by {by} {}", ago(c.at, now))];
    match c.until {
        Until::Deleted => {}
        Until::Landed => facts.push("until its branch lands".into()),
        Until::Days(days) => facts.push(format!("lasts {days} days")),
    }
    if c.heard > 0 {
        facts.push(format!("heard by {}", c.heard));
    }
    for (count, what) in [(c.helped, "helped"), (c.unneeded, "unneeded by")] {
        if count > 0 {
            facts.push(format!("{what} {count}"));
        }
    }
    if s.earlier {
        facts.push("its lines have changed since".into());
    }
    if let Some(mine) = c.mine {
        match mine.verdict {
            Some(Verdict::Helped) => facts.push("you: helped".into()),
            Some(Verdict::Unneeded) => facts.push("you: unneeded".into()),
            Some(Verdict::Wrong) => facts.push("you: wrong".into()),
            None => {}
        }
        if mine.settled {
            facts.push("your change to it waits for your branch to land".into());
        }
    }
    let mut text = format!(
        "{}  {}  {}\n  {}\n",
        id(c),
        location(&c.path, s.lines),
        facts.join(", "),
        field(&c.text, MAX_TEXT)
    );
    for line in disputed(c).as_deref().into_iter().chain(note) {
        text.push_str(&format!("  {line}\n"));
    }
    text
}
