//! Shared state uses the session's authenticated identity but never its wake cursor.
use substate_client::output;
use substate_protocol::{
    SessionId,
    keys::{Operation, Record},
};

/// What a key command shows once the service has answered it. A
/// subscription shows nothing: its waiter goes on to wait.
pub(super) fn shown(op: &Operation, records: &[Record], session: &SessionId) -> Option<String> {
    if matches!(op, Operation::Subscribe { .. }) {
        return None;
    }
    if let Operation::Unsubscribe { keys } = op {
        let not_watched = |key: &String| records.iter().any(|record| &record.key == key);
        return Some(
            keys.iter()
                .map(|key| {
                    if not_watched(key) {
                        format!("{key} wasn't watched.\n")
                    } else {
                        format!("Stopped watching {key}.\n")
                    }
                })
                .collect(),
        );
    }
    if let Operation::Tell { to, .. } = op {
        return Some(format!("Told {to}. Its listener reads it once.\n"));
    }
    // Reading or setting one key shows all of it; a listing stays short.
    let read = match op {
        Operation::State { key } => key
            .as_ref()
            .is_some_and(|key| !substate_protocol::keys::is_pattern(key)),
        _ => true,
    };
    Some(output::state(records, session, read))
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::keys::{NOT_WATCHED, Source, Writer};

    #[test]
    fn unwatch_says_what_it_dropped_and_what_was_not_watched() {
        let op = Operation::Unsubscribe {
            keys: vec!["test/login".into(), "build/**".into()],
        };
        let not_watched = Record {
            value: None,
            key: "build/**".into(),
            status: NOT_WATCHED.into(),
            commit: None,
            detail: None,
            link: None,
            version: 0,
            position: 3,
            source: Source {
                kind: Writer::Service,
                id: "substate".into(),
                at: 0,
            },
            expires_at: None,
        };
        let shown = shown(&op, &[not_watched], &SessionId("login".into()));
        assert_eq!(
            shown.as_deref(),
            Some("Stopped watching test/login.\nbuild/** wasn't watched.\n")
        );
    }
}
