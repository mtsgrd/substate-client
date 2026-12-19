//! Public participation is explicit and scoped to one existing binding.
//! Only the lookup uses IPC. The caller owns its short-lived HTTPS pool and
//! polling loop, so a slow verifier cannot stall the daemon or a private wait.
use crate::{HELP, Home, Request, exchange, fixture_mode};
use rustix::process::getppid;
use std::io::{self, Write};
use std::time::Duration;
use substate_client::{output::public as output, remote::Remote};
use substate_protocol::{
    SessionId,
    public::{self, Operation, Overlap, State, View},
};

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Once(Operation),
    Watch,
}

fn parse(words: &[&str]) -> io::Result<Command> {
    let operation = match words {
        ["watch"] => return Ok(Command::Watch),
        ["status"] => Operation::Status,
        ["preview"] => Operation::Preview,
        ["leave"] => Operation::Leave,
        ["join", ticket] | ["join", ticket, "--identify"] if output::valid_token(ticket) => {
            Operation::Join {
                ticket: (*ticket).into(),
                identify: words.len() == 3,
            }
        }
        ["mute", handle] if output::valid_token(handle) => Operation::Mute {
            handle: (*handle).into(),
        },
        ["report", handle] if output::valid_token(handle) => Operation::Report {
            handle: (*handle).into(),
        },
        _ => return Err(io::Error::other(HELP)),
    };
    Ok(Command::Once(operation))
}

pub(super) fn registration(home: &Home, name: &str) -> io::Result<SessionId> {
    let stream = home.connect()?.ok_or_else(|| {
        io::Error::other("expected a running daemon and an existing registration in this worktree")
    })?;
    let mut id = vec![];
    exchange(
        stream,
        Request::PublicRegistration {
            id: SessionId(name.to_owned()),
            checkout: crate::git_setup::discover(&std::env::current_dir()?)
                .map_err(io::Error::other)?,
        },
        &mut id,
    )?;
    let id = String::from_utf8(id).map_err(io::Error::other)?;
    if id.is_empty() {
        return Err(io::Error::other("missing registration"));
    }
    Ok(SessionId(id))
}

pub fn run(words: &[&str], name: &str) -> io::Result<()> {
    let command = parse(words)?;
    if fixture_mode()? {
        return Err(io::Error::other("public sharing requires a live worktree"));
    }
    let home = Home::private()?;
    let session = registration(&home, name)?;
    let remote = Remote::open(home.path()).map_err(io::Error::other)?;
    // Pin the opaque registration for the lifetime of this command. A new
    // session reusing the local name must never inherit an old watch.
    let request = |operation| {
        remote
            .public(&public::Request {
                session: session.clone(),
                operation,
            })
            .map_err(io::Error::other)
    };
    let mut out = io::stdout().lock();
    match command {
        Command::Once(op) => output::describe(&mut out, &request(op)?),
        Command::Watch => {
            let caller = getppid();
            let mut previous = Vec::new();
            while getppid() == caller {
                let view = request(Operation::Status)?;
                let poll = update(&mut out, &mut previous, &view)?;
                out.flush()?;
                let Some(delay) = poll else { break };
                std::thread::sleep(delay);
            }
            Ok(())
        }
    }
}

// Expiry is a countdown, not a new advisory. Compare each location, even
// when unrelated matches change or the service returns a different order.
fn update(
    out: &mut impl Write,
    previous: &mut Vec<Overlap>,
    view: &View,
) -> io::Result<Option<Duration>> {
    if view.state != State::Sharing {
        output::describe(out, view)?;
        return Ok(None);
    }
    let mut next = Vec::new();
    // Match the dashboard's verification budget. Refresh earlier at a
    // consent or overlap deadline instead of showing an expired order.
    let mut seconds = view.expires_in.min(15);
    for m in &view.matches {
        seconds = seconds.min(m.expires_in);
        let mut signal = m.clone();
        signal.expires_in = 0;
        if !next.contains(&signal) {
            if !previous.contains(&signal) {
                output::advisory(out, m)?;
            }
            next.push(signal);
        }
    }
    if next.is_empty() && !previous.is_empty() {
        writeln!(out, "Public overlaps cleared for this worktree.")?;
    }
    *previous = next;
    Ok(Some(Duration::from_secs(seconds.max(1))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::public::Order;

    #[test]
    fn only_a_join_can_disclose_the_verified_identity() {
        let join = |identify| {
            Command::Once(Operation::Join {
                ticket: "abc".into(),
                identify,
            })
        };
        assert_eq!(parse(&["join", "abc"]).unwrap(), join(false));
        assert_eq!(parse(&["join", "abc", "--identify"]).unwrap(), join(true));
        assert_eq!(parse(&["watch"]).unwrap(), Command::Watch);
        for words in [
            &["join"][..],
            &["join", "--identify"],
            &["join", "abc", "--other"],
            &["preview", "--identify"],
            &["watch", "abc"],
            &["mute", ""],
            &["report", "x\nother"],
        ] {
            assert!(parse(words).is_err());
        }
    }

    fn signal(handle: &str) -> Overlap {
        Overlap {
            handle: handle.into(),
            label: None,
            path: "src/lib.rs".into(),
            lines: None,
            order: Order::OtherFirst,
            expires_in: 60,
        }
    }

    fn changes(previous: &mut Vec<Overlap>, matches: Vec<Overlap>) -> String {
        let view = View {
            state: State::Sharing,
            expires_in: 180,
            matches,
            ..View::default()
        };
        let mut out = vec![];
        assert!(update(&mut out, previous, &view).unwrap().is_some());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn watch_only_emits_changed_advisories_until_the_overlap_clears() {
        let mut seen = Vec::new();
        let a = signal("a");
        let mut b = signal("b");
        let first = changes(&mut seen, vec![a.clone(), b.clone(), b.clone()]);
        assert_eq!(first.lines().count(), 2);
        assert!(first.contains("another contributor"));
        b.expires_in -= 5;
        assert!(changes(&mut seen, vec![b.clone(), a.clone()]).is_empty());
        b.order = Order::Uncertain;
        let change = changes(&mut seen, vec![a.clone(), b]);
        assert_eq!(change.lines().count(), 1);
        assert!(change.contains("handle=b  Possible overlap. No priority."));
        assert!(changes(&mut seen, vec![]).contains("cleared"));
        assert!(changes(&mut seen, vec![]).is_empty());
        assert!(changes(&mut seen, vec![a]).contains("They go first."));
    }

    #[test]
    fn watch_schedules_the_first_expiry_within_the_verification_budget() {
        let delay = |consent, overlap| {
            let view = View {
                state: State::Sharing,
                expires_in: consent,
                matches: vec![Overlap {
                    expires_in: overlap,
                    ..signal("a")
                }],
                ..View::default()
            };
            update(&mut io::sink(), &mut vec![], &view)
                .unwrap()
                .unwrap()
                .as_secs()
        };
        assert_eq!(delay(600, 90), 15);
        assert_eq!(delay(600, 9), 9);
        assert_eq!(delay(5, 9), 5);
        assert_eq!(delay(1, 0), 1);
    }

    #[test]
    fn watch_stops_on_withdrawal_or_verification_loss_without_replaying_data() {
        for state in [
            State::Off,
            State::Expired,
            State::Unverified,
            State::Stale,
            State::Limited,
        ] {
            let view = View {
                state,
                matches: vec![signal("old")],
                ..View::default()
            };
            let mut out = vec![];
            let mut seen = vec![signal("old")];
            assert_eq!(update(&mut out, &mut seen, &view).unwrap(), None);
            assert!(!String::from_utf8(out).unwrap().contains("handle="));
        }
    }
}
