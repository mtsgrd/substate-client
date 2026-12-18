//! Shared state uses the session's authenticated identity but never its wake cursor.
use super::{Action, Subscription};
use crate::live::Binding;
use substate_client::{output, remote::UNKNOWN_RESOURCE};
use substate_protocol::{Registration, Service, github, keys::Operation};

pub(super) fn error(action: &Action, message: &str) -> String {
    match (action, message) {
        (Action::Keys(Operation::Take { key, .. }), UNKNOWN_RESOURCE) => {
            format!("{message}. Create it first with substate create-resource {key} --session NAME")
        }
        _ => message.into(),
    }
}

pub(super) fn execute(
    service: &mut impl Service,
    actor: &Registration,
    binding: Option<&mut Binding>,
    sub: &mut Subscription,
) -> Result<Option<String>, &'static str> {
    let op = match &sub.action {
        Action::Repository(op) => {
            let records = service.repository(actor, op.clone())?;
            return Ok(Some(output::records(&records, &actor.session)));
        }
        Action::Keys(op) => op,
        _ => unreachable!("expected a state command"),
    };
    // Join the queue exactly once. A repeated Take could rejoin after an
    // expiry or explicit cancellation. State is a single nonblocking poll.
    let request = match op {
        Operation::Take { key, .. } if sub.queued => Operation::State {
            key: Some(format!("lease/{key}")),
        },
        _ => op.clone(),
    };
    let records = service.keys(actor, request)?;
    if matches!(op, Operation::Subscribe { .. }) {
        return Ok(None);
    }
    let reservation = if let Operation::Take { key, wait, .. } = op {
        let expected = format!("lease/{key}");
        let record = records
            .iter()
            .find(|r| r.key == expected && r.resource_created)
            .ok_or(UNKNOWN_RESOURCE)?;
        Some((record, *wait))
    } else {
        None
    };
    if let Some(binding) = binding {
        for record in &records {
            binding.track(record);
        }
    }
    if let Some((record, wait)) = reservation
        && !record.holders.contains(&actor.session)
    {
        sub.queued = wait && record.queue.contains(&actor.session);
        if sub.queued {
            return Ok(None);
        }
        return Err("lease unavailable");
    }
    // GitHub is optional. Only the combined listing can omit its records
    // when the app is absent. A specific GitHub request propagates errors.
    let github = if matches!(op, Operation::State { key: None }) {
        match service.repository(actor, github::Operation::State { key: None }) {
            Ok(records) => records,
            Err("machine access denied" | "repository service unavailable") => vec![],
            Err(message) => return Err(message),
        }
    } else {
        vec![]
    };
    Ok(Some(output::state(&records, &github, &actor.session)))
}
