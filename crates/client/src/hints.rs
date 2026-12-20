//! Repository instructions stay in the checkout. The editor and the agent
//! share validation, field expansion and Git history.
mod files;
mod server;
use crate::{git_setup, roles};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
};
use substate_client::output::hints::{EVENTS, Event, Values, expand};
use substate_protocol::roles::Evidence;

const ABSENT: &str = "(unavailable)";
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
    let dir = roles::config_dir(root, "hints", false).ok()?;
    let raw = roles::read(&dir.join(format!("{}.yaml", event.id))).ok()?;
    let text = event_instructions(event, &raw).ok()?;
    Some(
        expand(&text, values)
            .ok()?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

pub(super) fn role_text(root: &Path, text: &str, e: &Evidence) -> io::Result<String> {
    let branch = e.key.strip_prefix("branch/").and_then(|v| {
        v.strip_suffix("/head")
            .or_else(|| v.strip_suffix("/health"))
    });
    let default = text
        .contains("{{default_branch}}")
        .then(|| substate_observation::default_branch(root))
        .flatten();
    let mut values = vec![
        ("key", e.key.as_str()),
        ("value", e.value.as_str()),
        ("commit", e.commit.as_deref().unwrap_or(ABSENT)),
        ("default_branch", default.as_deref().unwrap_or(ABSENT)),
    ];
    if let Some(source) = &e.source {
        values.push(("source", source));
    } else if let Some(name) = branch {
        values.push(("branch", name));
    }
    expand(text, &values).map_err(io::Error::other)
}

fn role_fields(role: &roles::Definition) -> Vec<&'static str> {
    let mut names = vec!["key", "value", "commit", "default_branch"];
    if role.when.source.is_some() {
        names.push("source");
    } else if role.when.key.starts_with("branch/")
        && (role.when.key.ends_with("/head") || role.when.key.ends_with("/health"))
    {
        names.push("branch");
    }
    names
}

pub(super) fn validate_role(role: &roles::Definition) -> io::Result<()> {
    let values: Vec<_> = role_fields(role)
        .into_iter()
        .map(|name| (name, "sample"))
        .collect();
    expand(&role.instructions, &values)
        .map(drop)
        .map_err(io::Error::other)
}

#[derive(Clone, Copy)]
enum Hint<'a> {
    Role(&'a str),
    Event(Event),
}

impl<'a> Hint<'a> {
    fn parse(id: &'a str) -> io::Result<Self> {
        if let Some(name) = id
            .strip_prefix("role/")
            .filter(|n| substate_protocol::state::source_id(n))
        {
            return Ok(Self::Role(name));
        }
        EVENTS
            .iter()
            .find(|e| Some(e.id) == id.strip_prefix("event/"))
            .copied()
            .map(Self::Event)
            .ok_or_else(|| io::Error::other("Unknown hint"))
    }
    fn location(self) -> (&'static str, &'a str) {
        match self {
            Self::Role(name) => ("roles", name),
            Self::Event(e) => ("hints", e.id),
        }
    }
    fn path(self) -> String {
        let (dir, name) = self.location();
        format!(".substate/{dir}/{name}.yaml")
    }
    fn default_yaml(self) -> Option<String> {
        match self {
            Self::Role(name) => roles::TEMPLATES
                .iter()
                .find(|(t, _)| *t == name)
                .map(|(_, body)| format!("name: '{name}'\n{body}")),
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
            Self::Role(name) => {
                let r = roles::parse(name, raw)?;
                let fields = role_fields(&r);
                let mut trigger = r.when.key;
                if let Some(source) = r.when.source {
                    trigger = format!("{source} · {trigger}");
                }
                if let Some(value) = r.when.equals {
                    trigger.push_str(&format!(" = {value}"));
                }
                if let Some(default) = r.when.default_branch {
                    trigger.push_str(if default {
                        " · Default branch"
                    } else {
                        " · Other branches"
                    });
                }
                (r.instructions.trim_end().to_owned(), fields, trigger)
            }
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
            .ok_or_else(|| io::Error::other("Missing role"))?;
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

fn catalog(root: &Path) -> io::Result<Value> {
    let names = roles::names(root)?;
    let mut rows: Vec<_> = names
        .iter()
        .map(|n| json!({"id":format!("role/{n}"),"label":n}))
        .collect();
    for (name, _) in roles::TEMPLATES {
        if !names.iter().any(|n| n == name) {
            rows.push(json!({"id":format!("role/{name}"),"label":name,"template":true}));
        }
    }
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
        ["list"] => writeln!(out, "{}", catalog(&root)?),
        ["show", id] => writeln!(out, "{}", Hint::parse(id)?.open(&root)?),
        ["validate", id] => Hint::parse(id)?.open(&root).map(drop),
        ["history", id] => writeln!(out, "{}", files::history(&root, Hint::parse(id)?)?),
        _ => Err(io::Error::other(crate::HELP)),
    }
}

#[cfg(test)]
mod tests;
