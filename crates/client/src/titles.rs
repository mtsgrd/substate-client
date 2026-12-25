//! A session's name in the tool that runs it, so the dashboard calls it what
//! the person already does. Claude Code keeps it in the session's own file,
//! as records that hold nothing else. Only the latest of those is taken: no
//! other line is parsed, kept or sent.
use crate::runtime::Home;
use serde::Deserialize;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};
use substate_client::remote::TITLES;
use substate_protocol::validate_task_title;

const OFF: &str = "off";

/// How much of the end of the file to look in, then how much if that has no
/// title. Claude Code writes the title again as the session goes on.
const TAILS: [u64; 2] = [1 << 20, 16 << 20];

/// Longer than any title's record.
const RECORD: usize = 4096;

/// A title the person set goes before the one Claude Code wrote.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum Title {
    #[serde(rename = "custom-title", rename_all = "camelCase")]
    Custom { custom_title: String },
    #[serde(rename = "ai-title", rename_all = "camelCase")]
    Written { ai_title: String },
}

fn file(home: &Home) -> PathBuf {
    home.path().join(TITLES)
}

fn off() -> io::Result<bool> {
    match fs::read_to_string(file(&Home::base()?)) {
        Ok(text) => Ok(text.trim_end() == OFF),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// What to call the session that runs this command: empty for no name, where
/// titles are off, and None where the tool says nothing. A name is a nicety,
/// so whatever can't be read is None too, but for whether titles are off.
pub(super) fn current() -> io::Result<Option<String>> {
    if off()? {
        return Ok(Some(String::new()));
    }
    Ok(transcript().and_then(|path| latest(&path).ok().flatten()))
}

/// Where Claude Code keeps its files.
pub(super) fn claude() -> Option<PathBuf> {
    env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".claude")))
}

fn transcript() -> Option<PathBuf> {
    let id = env::var("CLAUDE_CODE_SESSION_ID").ok()?;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        return None;
    }
    // Each project has a directory. The session's is where it began, which
    // needn't be this worktree.
    fs::read_dir(claude()?.join("projects"))
        .ok()?
        .filter_map(|project| Some(project.ok()?.path().join(format!("{id}.jsonl"))))
        .find(|path| path.is_file())
}

fn latest(path: &Path) -> io::Result<Option<String>> {
    let mut file = fs::File::open(path)?;
    let size = file.metadata()?.len();
    for tail in TAILS {
        file.seek(SeekFrom::Start(size.saturating_sub(tail)))?;
        let mut end = Vec::new();
        (&file).take(tail).read_to_end(&mut end)?;
        let title = title(&end);
        if title.is_some() || size <= tail {
            return Ok(title);
        }
    }
    Ok(None)
}

fn title(lines: &[u8]) -> Option<String> {
    let mut written = None;
    for line in lines.rsplit(|c| *c == b'\n') {
        if line.len() > RECORD || !line.windows(7).any(|w| w == b"-title\"") {
            continue;
        }
        match serde_json::from_slice(line) {
            Ok(Title::Custom { custom_title }) => return fit(&custom_title),
            Ok(Title::Written { ai_title }) => written = written.or(Some(ai_title)),
            Err(_) => {}
        }
    }
    fit(&written?)
}

/// One line, no longer than a title may be.
fn fit(title: &str) -> Option<String> {
    let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = line.chars().take(120).collect();
    let short = short.trim_end();
    validate_task_title(short).ok()?;
    Some(short.to_owned())
}

/// What `--doing` says, to send: nothing where titles are off. Never an
/// error, or a session would go without its listener for a long line.
pub(super) fn doing(said: Option<&str>) -> io::Result<Option<String>> {
    let Some(said) = said else { return Ok(None) };
    Ok(Some(if off()? {
        String::new()
    } else {
        fit(said).unwrap_or_default()
    }))
}

/// What a command says of a line that the session has moved on from.
pub(super) fn old(name: &str, line: &str) -> String {
    format!(
        "You said \"{line}\" before your last wake or branch. Say what you do now: substate start --session {name} --doing \"…\""
    )
}

/// What a watch that ended adds to its rearm line.
pub(super) fn ask() -> Option<&'static str> {
    let sent = off().is_ok_and(|off| !off);
    sent.then_some("Add --doing \"…\" with what you do next or wait for, in one short line.")
}

/// `substate titles [on|off]`: whether this computer's sessions send them,
/// and what `--doing` says.
pub(super) fn run(words: &[&str]) -> io::Result<()> {
    let home = Home::base()?;
    match words {
        [] => {}
        ["on"] => match fs::remove_file(file(&home)) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        },
        [word] if *word == OFF => {
            fs::write(file(&home), format!("{OFF}\n"))?;
            // Sessions running here stop showing theirs now, not on their
            // next wake.
            if let Some(stream) = Home::private()?.client(false)? {
                crate::exchange(stream, crate::Request::ForgetTitles, io::sink())?;
            }
        }
        _ => return Err(io::Error::other(crate::HELP)),
    }
    writeln!(
        io::stdout(),
        "{}",
        if off()? {
            "Titles are off, and what --doing says stays here. Sessions are named by their branch, or by --title."
        } else {
            "Titles are on. A session goes by its title in Claude Code, updated when it starts or listens."
        }
    )
}

#[cfg(test)]
fn set(title: &str) -> String {
    serde_json::json!({"type":"custom-title","customTitle":title,"sessionId":"s"}).to_string()
}

#[test]
fn the_latest_title_the_person_set_is_taken_and_no_other_line() {
    let ai = r#"{"type":"ai-title","aiTitle":"Written","sessionId":"s"}"#;
    // A message that quotes a record is not one.
    let quoted = serde_json::json!({"type":"user","message":set("Quoted")}).to_string();
    let cut = r#"{"type":"custom-title","cus"#;
    for (lines, expected) in [
        (&[quoted.as_str()][..], None),
        (&[ai, &quoted], Some("Written")),
        (
            &[&set("First"), &set("Second\n  name"), ai, cut],
            Some("Second name"),
        ),
        (&[&set(" ")], None),
    ] {
        assert_eq!(title(lines.join("\n").as_bytes()).as_deref(), expected);
    }
}

#[test]
fn a_long_title_is_cut() {
    let long = set(&"é".repeat(200));
    assert_eq!(title(long.as_bytes()), Some("é".repeat(120)));
}

#[test]
fn a_title_far_from_the_end_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.jsonl");
    let mut text = String::from("{\"type\":\"custom-title\",\"customTitle\":\"Far\"}\n");
    text.push_str(&"x".repeat(2 << 20));
    fs::write(&path, text).unwrap();
    assert_eq!(latest(&path).unwrap().as_deref(), Some("Far"));
}
