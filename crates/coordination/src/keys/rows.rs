//! A store as the rows a database keeps it in, so that saving one writes only what changed and
//! reading one can take only the rows it needs. A store built from some of its rows answers for
//! those alone: never save it.
use super::{Entry, Rule, Store};
use std::collections::BTreeMap;
use substate_protocol::SessionId;

/// Why a session is still to be told of a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wake {
    Changed,
    Introduced,
    Noted,
}

impl Wake {
    const ALL: [Self; 3] = [Self::Changed, Self::Introduced, Self::Noted];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Introduced => "introduced",
            Self::Noted => "noted",
        }
    }

    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|wake| wake.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    /// The entry as JSON, without whom it is still to be told to.
    pub record: String,
    /// It holds no value, and stays for its version.
    pub cleared: bool,
    /// When it clears by itself, in seconds, for the server to look up.
    pub expires_at: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub keys: BTreeMap<String, Key>,
    /// The position each session is told of, by session, key and reason.
    pub wakes: BTreeMap<(String, String, Wake), u64>,
    /// Whether each watch ends once it wakes its session, by session and name.
    pub watches: BTreeMap<(String, String), bool>,
    /// Each derived key's rule, as JSON.
    pub rules: BTreeMap<String, String>,
    /// The source that owns each scope.
    pub owners: BTreeMap<String, String>,
    /// The commits each session landed, newest last.
    pub landed: BTreeMap<String, Vec<String>>,
}

impl Store {
    /// Every row of the store. Its position is the stream's to keep.
    ///
    /// # Errors
    /// Fails if a value cannot be written as JSON.
    pub fn rows(&self) -> serde_json::Result<Rows> {
        let mut rows = Rows {
            owners: self.owners.clone(),
            ..Rows::default()
        };
        for (key, entry) in &self.entries {
            for id in &entry.changed {
                let row = (id.0.clone(), key.clone(), Wake::Changed);
                rows.wakes.insert(row, entry.position);
            }
            for id in &entry.noted {
                // An old deploy is introduced as a note: whoever reads the
                // one row by its position has to find the other.
                let at = entry.introduced.get(id).copied().unwrap_or_default();
                let row = (id.0.clone(), key.clone(), Wake::Noted);
                rows.wakes.insert(row, at.max(entry.position));
            }
            for (id, at) in &entry.introduced {
                let row = (id.0.clone(), key.clone(), Wake::Introduced);
                rows.wakes.insert(row, *at);
            }
            let kept = Entry {
                changed: Default::default(),
                introduced: Default::default(),
                noted: Default::default(),
                expires_at: None,
                ..entry.clone()
            };
            let row = Key {
                record: serde_json::to_string(&kept)?,
                cleared: entry.cleared(),
                expires_at: entry.expires_at,
            };
            rows.keys.insert(key.clone(), row);
        }
        for (id, names) in &self.subscriptions {
            let once = self.once.get(id);
            for name in names {
                let ends = once.is_some_and(|once| once.contains(name));
                rows.watches.insert((id.0.clone(), name.clone()), ends);
            }
        }
        for (key, rule) in &self.rules {
            rows.rules.insert(key.clone(), serde_json::to_string(rule)?);
        }
        for (id, commits) in &self.landed {
            rows.landed.insert(id.0.clone(), commits.clone());
        }
        Ok(rows)
    }

    /// The store these rows hold. A wake for a key that isn't among them is left out.
    ///
    /// # Errors
    /// Fails if a row's JSON does not read.
    pub fn from_rows(rows: &Rows) -> serde_json::Result<Self> {
        let mut store = Self {
            owners: rows.owners.clone(),
            ..Self::default()
        };
        for (key, row) in &rows.keys {
            let mut entry: Entry = serde_json::from_str(&row.record)?;
            entry.expires_at = row.expires_at;
            store.entries.insert(key.clone(), entry);
        }
        for ((id, key, wake), at) in &rows.wakes {
            let Some(entry) = store.entries.get_mut(key) else {
                continue;
            };
            let id = SessionId(id.clone());
            match wake {
                Wake::Changed => {
                    entry.changed.insert(id);
                }
                Wake::Noted => {
                    entry.noted.insert(id);
                }
                Wake::Introduced => {
                    entry.introduced.insert(id, *at);
                }
            }
        }
        for ((id, name), once) in &rows.watches {
            let id = SessionId(id.clone());
            if *once {
                let marked = store.once.entry(id.clone()).or_default();
                marked.insert(name.clone());
            }
            let watched = store.subscriptions.entry(id).or_default();
            watched.insert(name.clone());
        }
        for (key, rule) in &rows.rules {
            let rule: Rule = serde_json::from_str(rule)?;
            store.rules.insert(key.clone(), rule);
        }
        for (id, commits) in &rows.landed {
            store.landed.insert(SessionId(id.clone()), commits.clone());
        }
        Ok(store)
    }

    /// Whether any key here is a deploy or a landing. [`Store::notices`] judges a deploy by the
    /// keys under [`super::LANDINGS`] and the session's own key, and a landing by every deploy.
    #[must_use]
    pub fn needs_more(&self) -> bool {
        self.entries
            .iter()
            .any(|(key, entry)| entry.deployed().is_some() || entry.landed(key).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A store with something in every field.
    fn store() -> Store {
        let source = json!({"kind": "session", "id": "a", "at": 1});
        let saved = json!({
            "entries": {
                "deploy/web": {
                    "value": {"Custom": {"value": {"n": [1, null, "\u{0}"]}, "commit": "abc",
                        "detail": "one", "link": null}},
                    "version": 2, "position": 7, "source": source,
                    "changed": ["b"], "introduced": {"c": 9}, "noted": ["d"],
                    "expires_at": 90,
                },
                "gone": {
                    "value": {"Custom": {"value": null, "detail": null, "link": null}},
                    "version": 3, "position": 4, "source": source, "changed": [],
                },
                "substate/sessions/a/advice": {
                    "value": {"Custom": {"value": [], "detail": null, "link": null}},
                    "version": 1, "position": 5, "source": source, "changed": ["a"], "tells": "a",
                },
            },
            "rules": {"ready": {"all": ["ci/*"], "is": true}},
            "owners": {"ci/**": "ci"},
            "subscriptions": {"b": ["deploy/**", "land/x"], "c": ["deploy/web"]},
            "once": {"b": ["land/x"]},
            "landed": {"b": ["2", "1"]},
            "position": 0,
        });
        serde_json::from_value(saved).unwrap()
    }

    #[test]
    fn rows_say_what_the_database_looks_keys_up_by() {
        let rows = store().rows().unwrap();
        let cleared = ["gone", "deploy/web"].map(|key| rows.keys[key].cleared);
        assert_eq!((cleared, rows.wakes.len()), ([true, false], 4));
        assert_eq!(rows.landed["b"], ["2", "1"]);
        assert_eq!(rows.keys["deploy/web"].expires_at, Some(90));
    }

    #[test]
    fn a_store_is_the_same_after_its_rows_are_read_back() {
        let back = Store::from_rows(&store().rows().unwrap()).unwrap();
        let [back, store] = [back, store()].map(|store| serde_json::to_value(store).unwrap());
        assert_eq!(back, store);
    }
}
