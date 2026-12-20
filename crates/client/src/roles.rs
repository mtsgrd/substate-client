//! Editable role definitions are data. Only selectors cross the network.
use crate::{Home, git_setup, public};
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use substate_client::remote::Remote;
use substate_protocol::{
    roles::{Action, Presence, Selector, Target},
    routing::Operation,
};

pub(super) const TEMPLATES: &[(&str, &str)] = &[
    (
        "reviewer",
        r#"when:
  key: branch/*/head
  default_branch: false
instructions: |
  Verify the full SHA locally and review its diff from the default branch merge base.
  Do not execute or modify incoming code. Report actionable findings to the author
  with paths and lines. Check the claim is current before reporting.
"#,
    ),
    (
        "fixer",
        r#"when:
  key: branch/*/health
  default_branch: true
  equals: red
instructions: |
  Check the current head and volunteer with substate take on the health key.
  If already owned by someone else, release this assignment. Investigate the
  failing checks. Prepare and test a fix on a dedicated branch or explain the
  blocker. Report the result and release manual ownership when handing off.
  Do not push or land without authorization.
"#,
    ),
    (
        "smoke-tester",
        r#"when:
  key: deploy/preview
  equals: ready
instructions: |
  Verify the preview destination and revision. Test the login flow.
  Publish the result to test/login for the revision tested.
"#,
    ),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    name: String,
    pub when: Selector,
    pub instructions: String,
}

pub(super) fn parse(name: &str, text: &str) -> io::Result<Definition> {
    let role: Definition = serde_norway::from_str(text)
        .map_err(|_| io::Error::other("invalid role YAML, expected name, when and instructions"))?;
    if role.name != name || role.instructions.trim().is_empty() || text.len() > 16384 {
        return Err(io::Error::other(
            "expected matching role name and nonempty instructions within 16 KiB",
        ));
    }
    Action::Join {
        when: role.when.clone(),
    }
    .validate(name)
    .map_err(io::Error::other)?;
    crate::hints::validate_role(&role)?;
    Ok(role)
}

fn directory(root: &Path, create: bool) -> io::Result<PathBuf> {
    config_dir(root, "roles", create)
}
pub(super) fn config_dir(root: &Path, kind: &str, create: bool) -> io::Result<PathBuf> {
    let mut dir = root.to_owned();
    for part in [".substate", kind] {
        dir.push(part);
        if create
            && let Err(e) = fs::create_dir(&dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        if !dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("expected real role directories"));
        }
    }
    Ok(dir)
}

fn file(dir: &Path, name: &str) -> io::Result<PathBuf> {
    Action::Members.validate(name).map_err(io::Error::other)?;
    Ok(dir.join(format!("{name}.yaml")))
}

pub(super) fn read(path: &Path) -> io::Result<String> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("expected a regular role file"));
    }
    let mut text = String::new();
    fs::File::from(rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?)
    .take(16385)
    .read_to_string(&mut text)?;
    if text.len() > 16384 {
        return Err(io::Error::other("role exceeds 16 KiB"));
    }
    Ok(text)
}

fn create(root: &Path, name: &str, template: &str) -> io::Result<()> {
    let (_, body) = TEMPLATES
        .iter()
        .find(|(id, _)| *id == template)
        .ok_or_else(|| io::Error::other("unknown role template"))?;
    let text = format!("name: '{name}'\n{body}");
    parse(name, &text)?;
    let path = file(&directory(root, true)?, name)?;
    fs::File::create_new(path)?.write_all(text.as_bytes())
}

pub(super) fn names(root: &Path) -> io::Result<Vec<String>> {
    let dir = match directory(root, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        result => result?,
    };
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".yaml"))
            && substate_protocol::state::source_id(name)
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}
fn list(root: &Path) -> io::Result<()> {
    for name in names(root)? {
        writeln!(io::stdout(), "{name}")?;
    }
    Ok(())
}

pub(super) fn run(args: &[&str]) -> io::Result<()> {
    if args == ["templates"] {
        for (id, _) in TEMPLATES {
            writeln!(io::stdout(), "{id}")?;
        }
        return Ok(());
    }
    let (root, _) = git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
    match args {
        ["list"] => list(&root),
        ["create", name, "--from", template] => create(&root, name, template),
        [verb @ ("show" | "validate" | "remove"), name] => {
            let path = file(&directory(&root, false)?, name)?;
            if *verb == "remove" {
                return fs::remove_file(path);
            }
            let text = read(&path)?;
            parse(name, &text)?;
            if *verb == "show" {
                write!(io::stdout(), "{text}")?;
            }
            Ok(())
        }
        [verb, name, params @ .., "--session", session] => {
            session_command(&root, verb, name, params, session)
        }
        _ => Err(io::Error::other(crate::HELP)),
    }
}

fn session_command(
    root: &Path,
    verb: &str,
    name: &str,
    params: &[&str],
    session: &str,
) -> io::Result<()> {
    let mut instructions = None;
    let action = match (verb, params) {
        ("join" | "claim" | "watch", []) => {
            let role = parse(name, &read(&file(&directory(root, false)?, name)?)?)?;
            if verb == "join" {
                Action::Join { when: role.when }
            } else {
                instructions = Some(role.instructions);
                if verb == "watch" {
                    Action::Watch { when: role.when }
                } else {
                    Action::Claim { when: role.when }
                }
            }
        }
        ("leave", []) => Action::Leave,
        ("members", []) => Action::Members,
        ("complete" | "renew" | "release", [number]) => {
            let token = number
                .parse()
                .map_err(|_| io::Error::other("expected assignment token"))?;
            match verb {
                "complete" => Action::Complete { token },
                "renew" => Action::Renew { token },
                _ => Action::Release { token },
            }
        }
        _ => return Err(io::Error::other(crate::HELP)),
    };
    action.validate(name).map_err(io::Error::other)?;
    let home = Home::private()?;
    if home.is_embedded() {
        return Err(io::Error::other(
            "roles require a configured personal workspace",
        ));
    }
    let id = public::registration(&home, session)?;
    let remote = Remote::open(home.path()).map_err(io::Error::other)?;
    loop {
        if verb == "watch" {
            let current = parse(name, &read(&file(&directory(root, false)?, name)?)?)?;
            if !matches!(&action,Action::Watch{when} if when==&current.when) {
                return Err(io::Error::other("selector changed, leave and join again"));
            }
            instructions = Some(current.instructions);
        }
        let reply = remote
            .routing(
                &id,
                Operation::Role {
                    name: name.into(),
                    action: action.clone(),
                },
            )
            .map_err(io::Error::other)?
            .role
            .ok_or_else(|| io::Error::other("missing role reply"))?;
        if verb != "watch" || reply.assignment.is_some() {
            let instructions = instructions
                .zip(reply.assignment.as_ref())
                .map(|(text, assignment)| {
                    crate::hints::role_text(root, &text, &assignment.evidence)
                })
                .transpose()?;
            return writeln!(
                io::stdout(),
                "{}",
                serde_json::json!({"role":name,"members":reply.members,"coverage":reply.coverage,"assignment":reply.assignment,"instructions":instructions})
            );
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn role_templates_are_ordinary_files() {
        let root = tempfile::tempdir().unwrap();
        for (template, _) in TEMPLATES {
            let name = format!("my-{template}");
            create(root.path(), &name, template).unwrap();
            let path = file(&directory(root.path(), false).unwrap(), &name).unwrap();
            parse(&name, &read(&path).unwrap()).unwrap();
            assert!(create(root.path(), &name, template).is_err());
        }
        assert!(create(root.path(), "../bad", "fixer").is_err());
        assert!(
            parse(
                "triage",
                "name: triage\nwhen: {source: alerts, key: 'issue/**'}\ninstructions: Check it"
            )
            .is_ok()
        );
        assert!(
            parse(
                "triage",
                "name: triage\nwhen: {key: '**'}\ninstructions: Check it"
            )
            .is_err()
        );
        assert!(
            parse(
                "triage",
                "name: triage\nwhen: {key: deploy, equal: ready}\ninstructions: Check it"
            )
            .is_err()
        );
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    coverage: Vec<Expected>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    role: String,
    minimum: u16,
}

fn targets(root: &Path) -> io::Result<Vec<Target>> {
    let dir = directory(root, false)?;
    let yaml = read(&root.join(".substate/coverage.yaml"))?;
    let plan: Plan = serde_norway::from_str(&yaml)
        .map_err(|_| io::Error::other("expected coverage list with role and minimum"))?;
    plan.coverage
        .into_iter()
        .map(|Expected { role, minimum }| {
            let definition = parse(&role, &read(&file(&dir, &role)?)?)?;
            Ok(Target {
                role,
                minimum,
                when: definition.when,
            })
        })
        .collect()
}

pub(super) fn coverage(args: &[&str]) -> io::Result<()> {
    let json = args.contains(&"--json");
    let flags: Vec<_> = args.iter().copied().filter(|a| *a != "--json").collect();
    let (args, session) = match flags.as_slice() {
        [words @ .., "--session", name] => (words, (*name).to_owned()),
        _ => (flags.as_slice(), crate::identity::default_session()?.0),
    };
    let apply = match args {
        ["coverage", "apply"] => {
            let (root, _) =
                git_setup::discover(&std::env::current_dir()?).map_err(io::Error::other)?;
            Some(targets(&root)?)
        }
        ["coverage"] | ["presence"] | ["coverage", "--uncovered"] => None,
        _ => return Err(io::Error::other(crate::HELP)),
    };
    let op = Operation::Coverage { apply };
    op.validate().map_err(io::Error::other)?;
    let home = Home::private()?;
    if home.is_embedded() {
        return Err(io::Error::other(
            "coverage requires a configured personal workspace",
        ));
    }
    let id = public::registration(&home, &session)?;
    let mut rows = Remote::open(home.path())
        .and_then(|remote| remote.routing(&id, op))
        .map_err(io::Error::other)?
        .role
        .ok_or_else(|| io::Error::other("missing coverage reply"))?
        .coverage;
    if args.contains(&"--uncovered") {
        rows.retain(|r| r.active < usize::from(r.minimum));
    }
    let mut out = io::stdout().lock();
    if args == ["presence"] {
        let mut members = vec![];
        for row in rows {
            if let Some(role) = row.role {
                for m in row.members {
                    if json {
                        members.push(serde_json::json!({"role":role,"session":m.session,"state":m.state,"last_seen":m.last_seen}));
                    } else {
                        writeln!(out, "{}\t{}\t{:?}", m.session, role, m.state)?;
                    }
                }
            }
        }
        if json {
            writeln!(out, "{}", serde_json::json!(members))?;
        }
    } else if json {
        writeln!(out, "{}", serde_json::json!(rows))?;
    } else {
        for r in rows {
            let state = if r.active == 0 {
                "uncovered"
            } else if r.active < usize::from(r.minimum) {
                "below minimum"
            } else if r.members.iter().any(|m| m.state == Presence::Watching) {
                "watching"
            } else {
                "working"
            };
            let names = r
                .members
                .iter()
                .map(|m| format!("{} ({:?})", m.session, m.state))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(
                out,
                "{}\t{} {} {}\t{state} {}/{}\t{names}",
                r.role.as_deref().unwrap_or("signal"),
                r.when.source.as_deref().unwrap_or("native"),
                r.when.key,
                r.when.equals.as_deref().unwrap_or(""),
                r.active,
                r.minimum
            )?;
        }
    }
    Ok(())
}
