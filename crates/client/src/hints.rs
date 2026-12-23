//! Repository instructions stay in the checkout. The editor and the agent
//! share validation, field expansion and Git history.
mod files;
mod server;
use crate::git_setup;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
};
use substate_client::output::hints::{EVENTS, Event, Values, expand};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Override {
    event: String,
    instructions: String,
}

fn event_instructions(event: Event, raw: &str) -> io::Result<String> {
    let doc: Override = serde_norway::from_str(raw)
        .map_err(|_| io::Error::other("Expected event and instructions"))?;
    if doc.event != event.id
        || doc.instructions.trim().is_empty()
        || doc.instructions.trim().chars().count() > 180
    {
        return Err(io::Error::other(
            "Expected matching event and 1–180 characters of guidance",
        ));
    }
    Ok(doc.instructions.trim().to_owned())
}

pub(super) fn event_text(root: &Path, event: Event, values: Values<'_>) -> Option<String> {
    let raw = files::current(root, Hint(event)).ok()??;
    render(&event_instructions(event, &raw).ok()?, values).ok()
}

/// Guidance as the agent reads it: the fields filled in, on one line. The
/// editor previews it the same way.
fn render(text: &str, values: Values<'_>) -> Result<String, &'static str> {
    Ok(expand(text, values)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

/// Where a checkout keeps its hints, from its root.
const DIR: &str = ".substate/hints";

/// The guidance for one event, in a file of its own there.
#[derive(Clone, Copy)]
struct Hint(Event);

impl Hint {
    fn parse(id: &str) -> io::Result<Self> {
        EVENTS
            .iter()
            .find(|e| Some(e.id) == id.strip_prefix("event/"))
            .copied()
            .map(Self)
            .ok_or_else(|| io::Error::other("Unknown hint"))
    }
    fn file_name(self) -> String {
        format!("{}.yaml", self.0.id)
    }
    fn path(self) -> String {
        format!("{DIR}/{}", self.file_name())
    }
    fn default_yaml(self) -> String {
        format!(
            "event: {}\ninstructions: |\n  {}\n",
            self.0.id, self.0.instructions
        )
    }
    fn describe(self, raw: &str) -> io::Result<Value> {
        let Event {
            fields, trigger, ..
        } = self.0;
        let text = event_instructions(self.0, raw)?;
        let values: Vec<_> = fields.iter().map(|&name| (name, "sample")).collect();
        expand(&text, &values).map_err(io::Error::other)?;
        Ok(json!({"text":text,"fields":fields,"trigger":trigger}))
    }
    fn open(self, root: &Path) -> io::Result<Value> {
        let current = files::current(root, self)?;
        let default = self.default_yaml();
        let raw = current.as_ref().unwrap_or(&default);
        let mut info = self.describe(raw)?;
        info["yaml"] = json!(raw);
        info["original"] = json!(current);
        info["path"] = json!(self.path());
        info["default"] = self.describe(&default)?["text"].take();
        Ok(info)
    }
}

fn catalog() -> Value {
    EVENTS
        .iter()
        .map(|e| json!({"id":format!("event/{}",e.id),"label":e.label}))
        .collect()
}

pub(super) fn run(args: &[&str]) -> io::Result<()> {
    let (root, _) = git_setup::checkout()?;
    let mut out = io::stdout();
    match args {
        ["edit"] | ["edit", "--no-open"] => server::serve(&root, args.len() == 1),
        ["list"] => writeln!(out, "{}", catalog()),
        ["show", id] => writeln!(out, "{}", Hint::parse(id)?.open(&root)?),
        ["validate", id] => Hint::parse(id)?.open(&root).map(drop),
        ["history", id] => writeln!(out, "{}", files::history(&root, Hint::parse(id)?)?),
        _ => Err(io::Error::other(crate::HELP)),
    }
}

#[cfg(test)]
mod tests;
