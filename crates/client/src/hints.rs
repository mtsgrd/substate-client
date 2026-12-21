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
    let dir = files::config_dir(root, "hints", false).ok()?;
    let raw = files::read(&dir.join(format!("{}.yaml", event.id))).ok()?;
    let text = event_instructions(event, &raw).ok()?;
    Some(
        expand(&text, values)
            .ok()?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

#[derive(Clone, Copy)]
enum Hint {
    Event(Event),
}

impl Hint {
    fn parse(id: &str) -> io::Result<Self> {
        EVENTS
            .iter()
            .find(|e| Some(e.id) == id.strip_prefix("event/"))
            .copied()
            .map(Self::Event)
            .ok_or_else(|| io::Error::other("Unknown hint"))
    }
    fn location(self) -> (&'static str, &'static str) {
        match self {
            Self::Event(e) => ("hints", e.id),
        }
    }
    fn path(self) -> String {
        let (dir, name) = self.location();
        format!(".substate/{dir}/{name}.yaml")
    }
    fn default_yaml(self) -> Option<String> {
        match self {
            Self::Event(e) => Some(format!(
                "event: {}\ninstructions: |\n  {}\n",
                e.id, e.instructions
            )),
        }
    }
    fn describe(self, raw: &str) -> io::Result<Value> {
        let (text, fields, trigger) = match self {
            Self::Event(e) => (
                event_instructions(e, raw)?,
                e.fields.to_vec(),
                e.trigger.to_owned(),
            ),
        };
        let values: Vec<_> = fields.iter().map(|&name| (name, "sample")).collect();
        expand(&text, &values).map_err(io::Error::other)?;
        Ok(json!({"text":text,"fields":fields,"trigger":trigger}))
    }
    fn open(self, root: &Path) -> io::Result<Value> {
        let current = files::current(root, self)?;
        let default = self.default_yaml();
        let raw = current
            .as_ref()
            .or(default.as_ref())
            .ok_or_else(|| io::Error::other("Missing hint"))?;
        let mut info = self.describe(raw)?;
        info["yaml"] = json!(raw);
        info["original"] = json!(current);
        info["path"] = json!(self.path());
        if let Some(yaml) = default {
            info["default"] = self.describe(&yaml)?["text"].take();
        }
        Ok(info)
    }
}

fn catalog() -> io::Result<Value> {
    let mut rows = Vec::new();
    for e in EVENTS {
        rows.push(json!({"id":format!("event/{}",e.id),"label":e.label}));
    }
    Ok(json!(rows))
}

pub(super) fn run(args: &[&str]) -> io::Result<()> {
    let (root, _) = git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
    let mut out = io::stdout();
    match args {
        ["edit"] | ["edit", "--no-open"] => server::serve(&root, args.len() == 1),
        ["list"] => writeln!(out, "{}", catalog()?),
        ["show", id] => writeln!(out, "{}", Hint::parse(id)?.open(&root)?),
        ["validate", id] => Hint::parse(id)?.open(&root).map(drop),
        ["history", id] => writeln!(out, "{}", files::history(&root, Hint::parse(id)?)?),
        _ => Err(io::Error::other(crate::HELP)),
    }
}

#[cfg(test)]
mod tests;
