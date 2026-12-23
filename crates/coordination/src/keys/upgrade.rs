//! What key stores saved before 0.5.0 held that today's reader refuses. The server passes every
//! saved store through [`upgrade`] once at start; both go once that has run in production.
use substate_protocol::keys::Json;

/// Brings one saved store into today's form: a reservation goes, a value saved as a status is a
/// value, and a watch name ending in `/`, which stood for every key under it, is its `/**`.
/// Whether anything changed.
pub fn upgrade(store: &mut Json) -> bool {
    let mut changed = false;
    if let Some(entries) = store.get_mut("entries").and_then(Json::as_object_mut) {
        let before = entries.len();
        entries.retain(|_, entry| entry.pointer("/value/Lease").is_none());
        changed = entries.len() < before;
        let values = entries
            .values_mut()
            .filter_map(|entry| entry.pointer_mut("/value/Custom"))
            .filter_map(Json::as_object_mut);
        for value in values {
            if let Some(word) = value.remove("status") {
                value.entry("value").or_insert(word);
                changed = true;
            }
        }
    }
    let names = store
        .get_mut("subscriptions")
        .and_then(Json::as_object_mut)
        .into_iter()
        .flat_map(|sessions| sessions.values_mut())
        .filter_map(Json::as_array_mut)
        .flatten();
    for name in names {
        if let Some(prefix) = name.as_str().and_then(|name| name.strip_suffix('/')) {
            let pattern = format!("{prefix}/**");
            *name = pattern.into();
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Store;
    use serde_json::json;

    #[test]
    fn a_store_saved_before_0_5_0_reads_as_it_meant_once_upgraded() {
        let mut saved = json!({
            "entries": {
                "lease/build": {
                    "value": {"Lease": {"slots": 1, "holders": ["a"]}},
                    "version": 2, "position": 3,
                    "source": {"kind": "session", "id": "a", "at": 1}, "changed": [],
                },
                "deploy/web": {
                    "value": {"Custom": {"status": "ready", "detail": null, "link": null}},
                    "version": 1, "position": 2,
                    "source": {"kind": "session", "id": "a", "at": 1}, "changed": [],
                },
            },
            "subscriptions": {"a": ["deploy/", "build/**"]},
            "position": 3,
        });
        assert!(upgrade(&mut saved));
        assert_eq!(
            saved["subscriptions"]["a"],
            json!(["deploy/**", "build/**"])
        );
        let store: Store = serde_json::from_value(saved.clone()).unwrap();
        assert!(store.status("lease/build").is_empty());
        assert_eq!(store.status("deploy/web")[0].value, Some(json!("ready")));
        // A store in today's form is left as it is.
        assert!(!upgrade(&mut saved));
        assert!(!upgrade(&mut serde_json::to_value(store).unwrap()));
    }
}
