//! What people read for a wire value, written once. The CLI calls these
//! functions. The dashboard imports `web/words.js`, which `javascript`
//! writes, so a rename here reaches both.
use crate::{Advice, groups::State};
use serde::Serialize;
use std::fmt::Write;

/// Who the dashboard says set a derived key.
pub const RULE_AUTHOR: &str = "A rule";

const ADVICE: [Advice; 5] = [
    Advice::Continue,
    Advice::Yield,
    Advice::Possible,
    Advice::Resume,
    Advice::Note,
];
const JOBS: [State; 3] = [State::Running, State::Waiting, State::Uncertain];

/// A session's part in an overlap, as a short label.
#[must_use]
pub fn advice(advice: Advice) -> &'static str {
    match advice {
        Advice::Continue => "Goes first",
        Advice::Yield => "Waiting",
        Advice::Possible => "Possible overlap",
        Advice::Resume => "Clear to resume",
        Advice::Note => "Same file edited",
    }
}

/// Where a job stands in its queue.
#[must_use]
pub fn job(state: State) -> &'static str {
    match state {
        State::Running => "Running",
        State::Waiting => "Waiting",
        State::Uncertain => "Lost contact",
    }
}

fn table<T: Serialize + Copy>(
    out: &mut String,
    name: &str,
    values: &[T],
    word: fn(T) -> &'static str,
) {
    let entries: serde_json::Map<String, serde_json::Value> = values
        .iter()
        .map(|&value| {
            let key = serde_json::to_value(value).expect("a unit variant");
            (
                key.as_str().expect("a named variant").to_owned(),
                word(value).into(),
            )
        })
        .collect();
    let json = serde_json::Value::Object(entries);
    let _ = writeln!(out, "export const {name} = {json};");
}

/// The module the dashboard imports, keyed by each value's wire name.
#[must_use]
pub fn javascript() -> String {
    let mut out = String::from(
        "// Generated from substate/crates/protocol/src/words.rs by bazel run //substate:words_write.\n// Change a word there, never here.\n",
    );
    table(&mut out, "adviceWords", &ADVICE, advice);
    table(&mut out, "jobWords", &JOBS, job);
    let _ = writeln!(
        out,
        "export const ruleSource = {:?};",
        crate::keys::RULE_SOURCE
    );
    let _ = writeln!(out, "export const ruleAuthor = {RULE_AUTHOR:?};");
    out
}

#[test]
fn every_wire_name_has_its_word() {
    let module = javascript();
    assert!(module.contains(r#""yield":"Waiting""#), "{module}");
    assert!(module.contains(r#""uncertain":"Lost contact""#), "{module}");
    assert_eq!(module.matches("export const ").count(), 4);
}
