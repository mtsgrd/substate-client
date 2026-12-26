//! Comments on a file, some of its lines or a directory: what someone
//! learned there, for each session that works there later. The service
//! stores them and what became of them, and never sees source: a client
//! says which lines a comment is about now.
use crate::{Lines, is_object_id, keys::one_line, validate_path};
use serde::{Deserialize, Serialize};

/// The longest comment, and the longest reason given with feedback.
pub const MAX_TEXT: usize = 400;
/// The comments one repository keeps at a time.
pub const MAX_COMMENTS: usize = 2_000;
/// The paths one `Near` asks about.
pub const MAX_PATHS: usize = 512;
/// The longest a comment with a number of days lasts.
pub const MAX_DAYS: u16 = 365;
/// The path that covers the whole repository.
pub const ROOT: &str = "./";

/// How long a comment stays, unless someone deletes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Until {
    #[default]
    Deleted,
    /// Its author's branch lands, or is dropped.
    Landed,
    Days(u16),
}

/// Lines as they are in the file at one commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub lines: Lines,
    pub commit: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The session did something differently because of it.
    Helped,
    /// True, and no use to the session.
    Unneeded,
    /// Not true, or no longer.
    Wrong,
}

/// What becomes of a comment whose code a session changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "fate", rename_all = "snake_case", deny_unknown_fields)]
pub enum Fate {
    Keep {
        anchor: Option<Anchor>,
    },
    Rewrite {
        text: String,
        anchor: Option<Anchor>,
    },
    Delete,
}

/// A version of a comment a session has been shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heard {
    pub id: u64,
    pub version: u32,
    /// While changing the lines it is about.
    #[serde(default)]
    pub lines: bool,
    /// And asked, before a push, what became of it.
    #[serde(default)]
    pub asked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Write {
        path: String,
        anchor: Option<Anchor>,
        text: String,
        #[serde(default)]
        until: Until,
    },
    /// What covers these paths, and the session's own disputed ones. Takes
    /// note first of what the session has `heard`.
    Near {
        paths: Vec<String>,
        #[serde(default)]
        heard: Vec<Heard>,
    },
    /// What is on, inside and above one path, or every comment.
    List {
        path: Option<String>,
    },
    /// `text` is why it helped, or what is true instead.
    Feedback {
        id: u64,
        verdict: Verdict,
        text: Option<String>,
    },
    Settle {
        id: u64,
        fate: Fate,
    },
}

/// What the asking session did with the version it is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mine {
    pub lines: bool,
    pub asked: bool,
    pub verdict: Option<Verdict>,
    /// It keeps, rewrites or deletes the comment once its branch lands.
    pub settled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub version: u32,
    pub path: String,
    pub anchor: Option<Anchor>,
    pub text: String,
    /// The session that wrote this version, by its name if it has one.
    pub by: Option<String>,
    /// The asking session wrote this version.
    pub own: bool,
    /// Seconds since 1970.
    pub at: u64,
    #[serde(default)]
    pub until: Until,
    /// Sessions that heard this version, and what they said of it.
    pub heard: u32,
    pub helped: u32,
    pub unneeded: u32,
    /// What is true instead, from the last session to say so.
    pub disputed: Option<String>,
    /// None until the asking session has heard this version.
    pub mine: Option<Mine>,
}

/// How closely a comment is about a path: the lines first, then the file,
/// then the nearest directory.
impl Comment {
    #[must_use]
    pub fn on_file(&self) -> bool {
        !self.path.ends_with('/')
    }

    /// Whether it is on the path or a directory above it.
    #[must_use]
    pub fn covers(&self, path: &str) -> bool {
        covers(&self.path, path)
    }
}

/// Whether a comment on `on` covers `path`.
#[must_use]
pub fn covers(on: &str, path: &str) -> bool {
    on == ROOT || on == path || (on.ends_with('/') && path.starts_with(on))
}

/// The path itself and every directory above it, as comments name them.
pub fn above(path: &str) -> impl Iterator<Item = &str> {
    let dirs = path.char_indices().filter(|(_, c)| *c == '/');
    dirs.map(|(at, _)| &path[..=at])
        .filter(move |dir| *dir != path)
        .chain([path, ROOT])
}

/// A file, a directory with its trailing slash, or the root.
pub fn validate_place(path: &str) -> Result<(), &'static str> {
    if path == ROOT {
        return Ok(());
    }
    if path.len() > 1024 {
        return Err("invalid relative path");
    }
    validate_path(path.strip_suffix('/').unwrap_or(path))
}

fn validate_text(text: &str) -> Result<(), &'static str> {
    if text.trim().is_empty() || !one_line(text, MAX_TEXT) {
        return Err("a comment is one line of up to 400 characters");
    }
    Ok(())
}

impl Anchor {
    fn validate(&self) -> Result<(), &'static str> {
        if self.lines.start > self.lines.end || !is_object_id(&self.commit) {
            return Err("invalid lines");
        }
        Ok(())
    }
}

fn validate_anchor(anchor: Option<&Anchor>) -> Result<(), &'static str> {
    anchor.map_or(Ok(()), Anchor::validate)
}

impl Operation {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Write {
                path,
                anchor,
                text,
                until,
            } => {
                validate_place(path)?;
                if anchor.is_some() && path.ends_with('/') {
                    return Err("a directory has no lines");
                }
                validate_anchor(anchor.as_ref())?;
                if matches!(until, Until::Days(days) if !(1..=MAX_DAYS).contains(days)) {
                    return Err("a comment lasts 1 to 365 days, or until it is deleted");
                }
                validate_text(text)
            }
            Self::Near { paths, heard } => {
                if paths.len() > MAX_PATHS || heard.len() > MAX_COMMENTS {
                    return Err("too many paths");
                }
                paths.iter().try_for_each(|path| validate_path(path))
            }
            Self::List { path } => path.as_deref().map_or(Ok(()), validate_place),
            Self::Feedback { verdict, text, .. } => match (verdict, text) {
                (Verdict::Unneeded, None) => Ok(()),
                (Verdict::Unneeded, Some(_)) => Err("--unneeded takes no reason"),
                (_, Some(text)) => validate_text(text),
                (Verdict::Helped, None) => Err("say why it helped"),
                (Verdict::Wrong, None) => Err("say what is true instead"),
            },
            Self::Settle { fate, .. } => match fate {
                Fate::Keep { anchor } => validate_anchor(anchor.as_ref()),
                Fate::Rewrite { text, anchor } => {
                    validate_anchor(anchor.as_ref())?;
                    validate_text(text)
                }
                Fate::Delete => Ok(()),
            },
        }
    }
}

#[test]
fn a_comment_covers_its_path_and_what_is_inside_it() {
    let paths = ["src/auth.ts", "src/", ROOT, "src/auth", "src/a/"];
    let covering = paths.map(|path| covers(path, "src/auth.ts"));
    assert_eq!(covering, [true, true, true, false, false]);
}

#[test]
fn above_a_path_are_its_directories_itself_and_the_root() {
    for (path, on) in [
        (
            "src/auth/login.ts",
            vec!["src/", "src/auth/", "src/auth/login.ts", ROOT],
        ),
        ("src/auth/", vec!["src/", "src/auth/", ROOT]),
    ] {
        assert_eq!(above(path).collect::<Vec<_>>(), on);
    }
}

#[test]
fn rejects_what_would_not_read_as_one_comment() {
    let (order, long) = ("Keep the order.", "x".repeat(MAX_TEXT + 1));
    for (path, text, until, valid) in [
        ("src/auth.ts", order, Until::Deleted, true),
        ("src/", order, Until::Days(7), true),
        (ROOT, order, Until::Landed, true),
        ("../auth.ts", order, Until::Deleted, false),
        ("src/", "Two\nlines", Until::Deleted, false),
        ("src/", " ", Until::Deleted, false),
        ("src/", &long, Until::Deleted, false),
        ("src/", order, Until::Days(0), false),
    ] {
        let write = Operation::Write {
            path: path.into(),
            anchor: None,
            text: text.into(),
            until,
        };
        assert_eq!(write.validate().is_ok(), valid, "{write:?}");
    }
}

#[test]
fn a_verdict_that_changes_something_says_what() {
    for (verdict, text, valid) in [
        (Verdict::Helped, None, false),
        (Verdict::Wrong, None, false),
        (Verdict::Unneeded, None, true),
        (Verdict::Wrong, Some("It retries.".to_owned()), true),
    ] {
        let id = 1;
        let feedback = Operation::Feedback { id, verdict, text };
        assert_eq!(feedback.validate().is_ok(), valid, "{verdict:?}");
    }
}
