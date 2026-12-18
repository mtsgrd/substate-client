//! Only the owner's opt-in view can reach this renderer. Public advice
//! never enters a private Batch, diagnostic record or reminder.
use super::{field, range};
use std::io::{self, Write};
use substate_protocol::{
    github::GitContext,
    public::{Order, Overlap, PRECEDENCE_SECONDS, State, View},
};

// Keep opaque tickets and handles single, inert command arguments.
pub fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._~=-".contains(&c))
}

fn token(value: &str) -> io::Result<&str> {
    valid_token(value)
        .then_some(value)
        .ok_or_else(|| io::Error::other("invalid public token"))
}

fn label(name: Option<&str>) -> String {
    name.filter(|s| !s.is_empty()).map_or_else(
        || "another contributor".into(),
        |s| format!("{:?}", field(s, 80)),
    )
}

pub fn advisory(out: &mut impl Write, m: &Overlap) -> io::Result<()> {
    let order = match m.order {
        Order::YouFirst => "You go first.",
        Order::OtherFirst => "They go first.",
        Order::Uncertain => "Possible overlap. No priority.",
    };
    let location = m.lines.map_or_else(|| "path only".into(), range);
    writeln!(
        out,
        "Public advisory handle={}  {order} Editing remains open. expires_in={}s  with={}  path={:?} {location}",
        token(&m.handle)?,
        m.expires_in,
        label(m.label.as_deref()),
        field(&m.path, 120)
    )
}

fn state(state: State) -> &'static str {
    match state {
        State::Off => "off",
        State::Preview => "preview",
        State::Sharing => "sharing",
        State::Unverified => "unverified",
        State::Limited => "limited",
        State::Expired => "expired",
        State::Stale => "stale",
    }
}

pub fn describe(out: &mut impl Write, view: &View) -> io::Result<()> {
    write!(out, "public {}", state(view.state))?;
    let message = match view.state {
        State::Off => "Sharing is off for this worktree.",
        State::Unverified => "Cannot verify the public upstream or tracking branch.",
        State::Limited => "Request limit reached. Check the sharing status again later.",
        State::Expired => "Sharing expired. Preview this worktree again to rejoin.",
        State::Stale => "The worktree changed. Review a new preview before joining.",
        State::Preview | State::Sharing => {
            writeln!(out, " expires_in={}s", view.expires_in)?;
            return details(out, view);
        }
    };
    writeln!(out, "  {message}")
}

fn details(out: &mut impl Write, view: &View) -> io::Result<()> {
    let (Some(fork), Some(upstream)) = (&view.fork, &view.upstream) else {
        return Err(io::Error::other("missing public repository"));
    };
    if !GitContext::valid_slug(fork) || !GitContext::valid_slug(upstream) {
        return Err(io::Error::other("invalid public repository"));
    }
    writeln!(out, "fork={fork} upstream={upstream}")?;
    if view.state == State::Preview {
        writeln!(
            out,
            "Preview only for this worktree. Only opted-in contributors see matching paths and ranges."
        )?;
        writeln!(
            out,
            "These can reveal unpublished work. File contents, branches, private sessions and commits stay private."
        )?;
        writeln!(
            out,
            "Advisory order lasts at most {PRECEDENCE_SECONDS}s with a cooldown. Editing remains open."
        )?;
        writeln!(out, "Default identity is another contributor.")?;
        if let Some(name) = &view.identity {
            writeln!(out, "Optional --identify label={}", label(Some(name)))?;
        }
    } else {
        writeln!(out, "identity={}", label(view.identity.as_deref()))?;
    }
    // A consent preview must not silently truncate the allowlist. Escape
    // untrusted paths as string literals and print the ticket last.
    writeln!(
        out,
        "Eligible upstream paths for this worktree ({})",
        view.files.len()
    )?;
    for (path, lines) in &view.files {
        write!(out, "  path={path:?}")?;
        if let Some(lines) = lines {
            for &span in lines {
                write!(out, "  {}", range(span))?;
            }
        } else {
            write!(out, "  path only")?;
        }
        writeln!(out)?;
    }
    if view.state == State::Preview {
        let ticket = view
            .ticket
            .as_deref()
            .ok_or_else(|| io::Error::other("missing preview ticket"))?;
        writeln!(out, "ticket={}", token(ticket)?)?;
    } else {
        for m in &view.matches {
            advisory(out, m)?;
        }
    }
    Ok(())
}
