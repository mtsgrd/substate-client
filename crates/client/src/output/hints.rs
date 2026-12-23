//! Runtime-independent wording. The delivery envelope and routing remain fixed.
use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
pub struct Event {
    pub id: &'static str,
    pub label: &'static str,
    pub trigger: &'static str,
    pub instructions: &'static str,
    pub fields: &'static [&'static str],
}

const GIT: &[&str] = &["branch", "commit"];
pub const FAILED: Event = Event {
    id: "ci-failed",
    label: "CI failure",
    trigger: "Checks fail on a branch",
    instructions: "Inspect the failing checks and reproduce locally.",
    fields: GIT,
};
pub const PASSED: Event = Event {
    id: "ci-passed",
    label: "CI success",
    trigger: "Checks pass on a branch",
    instructions: "Review the result before merging.",
    fields: GIT,
};
pub const LANDED: Event = Event {
    id: "landed",
    label: "Landing",
    trigger: "A landing touches your work",
    instructions: "Review the new base before continuing.",
    fields: GIT,
};
pub const OVERLAP: Event = Event {
    id: "overlap",
    label: "Overlapping edits",
    trigger: "Another session has precedence",
    instructions: "Its branch isn't pushed. If yours is tested and no pushed branch is ahead of you, push now to go first. Otherwise carry on: you'll be told once it's pushed, and can build on it.",
    fields: &["path"],
};
pub const REPORT: Event = Event {
    id: "report",
    label: "Integration report",
    trigger: "An integration report reaches this session",
    instructions: "Review the current report.",
    fields: &["source", "key"],
};
pub const STATUS: Event = Event {
    id: "status",
    label: "Status change",
    trigger: "A watched status changes",
    instructions: "Review the current state.",
    fields: &["key", "status"],
};
pub const EVENTS: &[Event] = &[FAILED, PASSED, OVERLAP, LANDED, REPORT, STATUS];

pub type Values<'a> = &'a [(&'a str, &'a str)];

/// Only substitute known names once. Never interpret a value as template syntax.
pub fn expand(text: &str, values: Values<'_>) -> Result<String, &'static str> {
    if text.trim().is_empty() || text.len() > 16384 {
        return Err("Expected nonempty instructions within 16 KiB");
    }
    if text
        .chars()
        .any(|c| !matches!(c, '\n' | '\r' | '\t') && super::safe_char(c) != c)
    {
        return Err("Unexpected control character in instructions");
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("{{") {
        if before.contains("}}") {
            return Err("Unexpected closing braces");
        }
        let (key, tail) = after.split_once("}}").ok_or("Missing closing braces")?;
        let (_, v) = values
            .iter()
            .find(|(k, _)| *k == key)
            .ok_or("Use only the listed fields")?;
        out.push_str(before);
        out.push_str(&super::field(v, 1024));
        if out.len() > 32768 {
            return Err("Expanded instructions too long");
        }
        rest = tail;
    }
    if rest.contains("}}") {
        return Err("Unexpected closing braces");
    }
    if out.len() + rest.len() > 32768 {
        return Err("Expanded instructions too long");
    }
    out.push_str(rest);
    Ok(out)
}

pub type Lookup<'a> = dyn Fn(Event, Values<'_>) -> Option<String> + 'a;

pub(super) fn guidance(event: Event, values: Values<'_>, lookup: &Lookup<'_>) -> String {
    lookup(event, values)
        .map(|text| format!("Repository hint: {text}"))
        .unwrap_or_else(|| event.instructions.into())
}
