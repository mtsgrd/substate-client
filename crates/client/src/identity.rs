//! A local CLI default, separate from the daemon's opaque registration ID.
use std::io;
use std::path::Path;
use substate_protocol::{SessionId, Surface};

pub(super) fn default_session() -> io::Result<SessionId> {
    // Fixture actors are named in the scenario, independent of any checkout.
    if crate::fixture_mode()? {
        return Err(io::Error::other(crate::HELP));
    }
    let run = substate_client::remote::cloud_run(&crate::Home::base_path()?);
    let dir = std::env::current_dir()?;
    let checkout = checkout_session(&dir, run.as_deref(), None)?;
    let Some(agent) = agent() else {
        return Ok(checkout);
    };
    let own = checkout_session(&dir, run.as_deref(), Some(&agent))?;
    // Without a daemon to ask, no other agent is at work here.
    Ok(ask(&checkout, own, agent).unwrap_or(checkout))
}

fn ask(checkout: &SessionId, own: SessionId, agent: String) -> Option<SessionId> {
    let stream = crate::Home::private().ok()?.connect().ok()??;
    let request = crate::Request::Own {
        checkout: checkout.clone(),
        own,
        agent,
    };
    let mut id = vec![];
    crate::exchange(stream, request, &mut id).ok()?;
    let id = String::from_utf8(id).ok()?;
    (!id.is_empty()).then_some(SessionId(id))
}

/// Which agent runs this command, where its tool says: one it began in turn
/// has both tools' IDs, and so is another.
pub(super) fn agent() -> Option<String> {
    let ids = ["CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID"].map(|name| {
        let id = std::env::var(name).unwrap_or_default();
        id.chars().take(128).collect::<String>()
    });
    ids.iter().any(|id| !id.is_empty()).then(|| ids.join("/"))
}

/// Where that agent's tool runs, if it says. An editor or a script is neither.
pub(super) fn surface() -> Option<Surface> {
    let var = |name| std::env::var(name).unwrap_or_default();
    if var("CODEX_THREAD_ID").is_empty() {
        return match var("CLAUDE_CODE_ENTRYPOINT").as_str() {
            "claude-desktop" => Some(Surface::App),
            "cli" => Some(Surface::Terminal),
            _ => None,
        };
    }
    match var("CODEX_INTERNAL_ORIGINATOR_OVERRIDE").as_str() {
        "" => Some(Surface::Terminal),
        "Codex Desktop" => Some(Surface::App),
        _ => None,
    }
}

/// That agent's session on claude.ai, while Remote Control has it there.
/// Claude Code says so only in the record it keeps of each running process,
/// which it doesn't document: whatever can't be read there is None.
pub(super) fn remote() -> Option<String> {
    let process: u32 = std::env::var("CLAUDE_PID").ok()?.parse().ok()?;
    let session = std::env::var("CLAUDE_CODE_SESSION_ID").ok()?;
    let sessions = crate::titles::claude()?.join("sessions");
    let record = std::fs::read(sessions.join(format!("{process}.json"))).ok()?;
    on_claude_ai(&record, &session)
}

/// Nothing else in the record is kept or sent.
fn on_claude_ai(record: &[u8], session: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Record {
        session_id: String,
        bridge_session_id: Option<String>,
    }
    let record: Record = serde_json::from_slice(record).ok()?;
    // A record can be left by a process whose ID was used again.
    (record.session_id == session)
        .then_some(record.bridge_session_id)
        .flatten()
}

/// Every cloud container has the repository at the same path, so its run
/// tells its session from the others'.
fn checkout_session(dir: &Path, run: Option<&str>, agent: Option<&str>) -> io::Result<SessionId> {
    let (root, repository) = crate::git_setup::discover(dir).map_err(io::Error::other)?;
    // Match the observer's repository identity scheme. The canonical root
    // distinguishes linked checkouts. Neither HEAD nor a branch name is stable.
    let mut input = format!("substate-session-v1\0{}\0", repository.0).into_bytes();
    input.extend_from_slice(root.as_os_str().as_encoded_bytes());
    if let Some(run) = run {
        input.push(0);
        input.extend_from_slice(run.as_bytes());
    }
    if let Some(agent) = agent {
        input.extend_from_slice(b"\0agent\0");
        input.extend_from_slice(agent.as_bytes());
    }
    let digest = substate_observation::hash_object(&root, &input)?
        .ok_or_else(|| io::Error::other("cannot identify checkout"))?;
    Ok(SessionId(format!("auto-{digest}")))
}

#[cfg(test)]
mod worktrees {
    include!("../../../tests/fixtures/worktrees.rs");
}

#[cfg(test)]
fn own(root: &std::path::Path) -> SessionId {
    checkout_session(root, None, None).unwrap()
}

#[test]
fn each_worktree_run_and_agent_has_a_session_of_its_own() {
    let repo = worktrees::Repo::new();
    let mut ids = vec![own(&repo.main), own(&repo.linked)];
    for name in ["one", "two"] {
        ids.push(checkout_session(&repo.main, Some(name), None).unwrap());
        ids.push(checkout_session(&repo.main, None, Some(name)).unwrap());
    }
    let distinct = std::collections::BTreeSet::from_iter(&ids);
    assert_eq!(distinct.len(), ids.len());
}

#[test]
fn a_checkouts_session_says_nothing_of_it() {
    let id = own(&worktrees::Repo::new().linked);
    let suffix = id.0.strip_prefix("auto-").unwrap();
    assert!(substate_protocol::is_object_id(suffix));
}

#[test]
fn a_checkouts_session_is_the_same_through_an_alias() {
    let repo = worktrees::Repo::new();
    let alias = repo.main.join("private-alias");
    std::os::unix::fs::symlink(&repo.linked, &alias).unwrap();
    assert_eq!(own(&alias.join("src")), own(&repo.linked));
}

#[test]
fn a_checkouts_session_is_the_same_on_any_branch() {
    let repo = worktrees::Repo::new();
    let before = own(&repo.linked);
    for to in [["--detach", &repo.base], ["-c", "private-branch"]] {
        worktrees::git(&repo.linked, &[&["switch"], &to[..]].concat());
        assert_eq!(own(&repo.linked), before);
    }
}

#[test]
fn a_session_is_on_claude_ai_only_where_its_own_record_says() {
    let on = br#"{"pid":7,"sessionId":"one","bridgeSessionId":"session_1"}"#;
    assert_eq!(on_claude_ai(on, "one").as_deref(), Some("session_1"));
    assert_eq!(on_claude_ai(on, "two"), None);
    for off in [
        r#"{"sessionId":"one"}"#,
        r#"{"sessionId":"one","bridgeSessionId":null}"#,
        "{",
    ] {
        assert_eq!(on_claude_ai(off.as_bytes(), "one"), None);
    }
}

#[test]
fn outside_a_checkout_does_not_expose_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let error = checkout_session(dir.path(), None, None)
        .unwrap_err()
        .to_string();
    assert!(!error.contains(dir.path().to_str().unwrap()));
}
