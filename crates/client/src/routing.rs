//! Preferences belong to this already registered personal session. They
//! neither consume pending advice nor edit ordinary key subscriptions.
use crate::{Home, public};
use std::io::{self, Write};
use substate_client::remote::Remote;
use substate_protocol::routing::{Decision, Operation, Rule};

pub(super) fn run(args: &[&str]) -> io::Result<()> {
    let (name, operation) = match args {
        ["routing", "list", "--session", name] => (*name, Operation::List),
        [
            "routing",
            verb @ ("watch" | "unwatch" | "mute" | "unmute"),
            source,
            pattern,
            "--session",
            name,
        ] => (
            *name,
            Operation::Set {
                rule: Rule {
                    source: (*source).into(),
                    pattern: (*pattern).into(),
                    mute: matches!(*verb, "mute" | "unmute"),
                },
                enabled: matches!(*verb, "watch" | "mute"),
            },
        ),
        ["why", source, key, "--session", name] => (
            *name,
            Operation::Why {
                source: (*source).into(),
                key: (*key).into(),
            },
        ),
        _ => {
            return Err(io::Error::other(
                "usage: substate routing watch|unwatch|mute|unmute SOURCE PATTERN --session NAME, routing list --session NAME, or why SOURCE KEY --session NAME",
            ));
        }
    };
    operation.validate().map_err(io::Error::other)?;
    let home = Home::private()?;
    if home.is_embedded() {
        return Err(io::Error::other(
            "routing requires a configured personal workspace",
        ));
    }
    let id = public::registration(&home, name)?;
    let response = Remote::open(home.path())
        .and_then(|remote| remote.routing(&id, operation))
        .map_err(io::Error::other)?;
    let mut out = io::stdout().lock();
    if let Some(why) = response.why {
        writeln!(
            out,
            "Report v{} at position {}. {}",
            why.version,
            why.position,
            why.actual
                .map_or("This session was not present.", Decision::explanation)
        )?;
        if why.unclaimed {
            writeln!(out, "No session owned or asked for this signal.")?;
        }
        return writeln!(
            out,
            "Next transition with current preferences: {}",
            why.preview.explanation()
        );
    }
    if response.rules.is_empty() {
        return writeln!(out, "No saved integration watches or mutes.");
    }
    for rule in response.rules {
        let verb = if rule.mute { "mute" } else { "watch" };
        writeln!(out, "{verb} {} {}", rule.source, rule.pattern)?;
    }
    Ok(())
}
