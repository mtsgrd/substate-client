//! Shared state uses the session's authenticated identity but never its wake cursor.
use super::{Action, Subscription};
use substate_client::output;
use substate_protocol::{Registration, Service, keys::Operation};

pub(super) fn execute(
    service: &mut impl Service,
    actor: &Registration,
    sub: &Subscription,
) -> Result<Option<String>, &'static str> {
    let Action::Keys(op) = &sub.action else {
        unreachable!("expected a state command")
    };
    let records = service.keys(actor, op.clone())?;
    if matches!(op, Operation::Subscribe { .. }) {
        return Ok(None);
    }
    // Reading or setting one key shows all of it; a listing stays short.
    let read = match op {
        Operation::State { key } => key
            .as_ref()
            .is_some_and(|key| !substate_protocol::keys::is_pattern(key)),
        _ => true,
    };
    Ok(Some(output::state(&records, &actor.session, read)))
}
