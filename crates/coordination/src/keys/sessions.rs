//! What each active session's key holds. A session reads or watches
//! `substate/sessions/NAME` to learn who else is working and where they meet.
use std::collections::BTreeMap;
use substate_protocol::keys::{BuiltIn, Json};
use substate_protocol::{SessionId, WorkingSet};

/// A value stays far below the 16 KiB limit however large a change is.
const MAX_FILES: usize = 100;
const MAX_OVERLAPS: usize = 50;

fn object(fields: impl IntoIterator<Item = (&'static str, Json)>) -> Json {
    fields
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// A reported session name as it appears in keys and advice.
pub(crate) fn word(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// One key word per session: the name it was started with, lower-cased, or
/// its ID. A second session with the same name gets `-2`, in ID order.
pub(crate) fn names(active: &BTreeMap<SessionId, WorkingSet>) -> BTreeMap<&SessionId, String> {
    let mut wanted: Vec<_> = active
        .iter()
        // An actor with no base is the dashboard itself, not a worktree.
        .filter(|(_, work)| !work.base.is_empty())
        .map(|(id, work)| {
            let name = work.session_name.as_deref().unwrap_or(&id.0);
            (word(name), id)
        })
        .collect();
    wanted.sort();
    let mut taken: BTreeMap<String, usize> = BTreeMap::new();
    wanted
        .into_iter()
        .map(|(name, id)| {
            let count = taken.entry(name.clone()).or_default();
            *count += 1;
            let unique = if *count == 1 {
                name
            } else {
                format!("{name}-{count}")
            };
            (id, unique)
        })
        .collect()
}

#[must_use]
pub fn project(active: &BTreeMap<SessionId, WorkingSet>) -> BTreeMap<String, BuiltIn> {
    let names = names(active);
    let mut editors: BTreeMap<&str, Vec<&SessionId>> = BTreeMap::new();
    for id in names.keys() {
        for path in active[*id].files.keys() {
            editors.entry(path).or_default().push(id);
        }
    }
    names
        .iter()
        .map(|(id, name)| {
            let work = &active[*id];
            // Sessions in one checkout report the same edits, whoever made them.
            let elsewhere = |other: &SessionId| {
                work.checkout.is_none() || active[other].checkout != work.checkout
            };
            let overlaps: Vec<Json> = work
                .files
                .keys()
                .filter_map(|path| {
                    let with: Vec<Json> = editors[path.as_str()]
                        .iter()
                        .filter(|other| *other != id && elsewhere(other))
                        .map(|other| names[*other].clone().into())
                        .collect();
                    (!with.is_empty())
                        .then(|| object([("path", path.clone().into()), ("with", with.into())]))
                })
                .take(MAX_OVERLAPS)
                .collect();
            let files: Vec<Json> = work
                .files
                .keys()
                .take(MAX_FILES)
                .map(|path| path.clone().into())
                .collect();
            let value = object([
                ("id", id.0.clone().into()),
                ("title", work.task_title.clone().into()),
                ("files", files.into()),
                (
                    "more_files",
                    work.files.len().saturating_sub(MAX_FILES).into(),
                ),
                ("overlaps", overlaps.into()),
            ]);
            (
                name.clone(),
                BuiltIn {
                    value,
                    commit: None,
                    about: None,
                },
            )
        })
        .collect()
}
