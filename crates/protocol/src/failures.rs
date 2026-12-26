//! Tests that fail for a session, and who else sees them fail. A test is
//! its name as the runner prints it. A client says which commit a run was
//! on; whether one commit holds another is Git's to say, so the service
//! compares none. It never sees a test's output or source.
use crate::{is_object_id, keys::one_line};
use serde::{Deserialize, Serialize};

/// The longest test name.
pub const MAX_NAME: usize = 300;
/// The longest cause a fixer gives.
pub const MAX_CAUSE: usize = 200;
/// The tests one repository keeps at a time.
pub const MAX_TESTS: usize = 2_000;
/// How long a test is kept after its last report, with where it was over.
pub const DAYS: i32 = 7;
/// How long it is said to fail once nobody reports that again, unless
/// someone is fixing it.
pub const FAILS_DAYS: i32 = 1;

/// Where a test ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub commit: String,
    /// Where that commit left the default branch: itself, if it is on it.
    pub base: String,
    /// There were edits no commit holds.
    #[serde(default)]
    pub edited: bool,
}

impl Run {
    /// On a commit of the default branch as it is, with nothing on top.
    #[must_use]
    pub fn on_default(&self) -> bool {
        !self.edited && self.commit == self.base
    }

    fn validate(&self) -> Result<(), &'static str> {
        if is_object_id(&self.commit) && is_object_id(&self.base) {
            Ok(())
        } else {
            Err("invalid commit")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    /// Who sees it fail? Reports nothing.
    Asks { test: String },
    /// It fails here: who else sees that?
    Fails { test: String, run: Run },
    /// The session fixes it. The first to say so does.
    Fixing {
        test: String,
        run: Run,
        cause: String,
    },
    /// It passes here. `over` is the client's word that this is a run on the
    /// default branch no older than where the test fails.
    Passed { test: String, run: Run, over: bool },
    /// The session no longer fixes it.
    Release { test: String },
    /// One test, or each that fails for someone. Reports nothing.
    List { test: Option<String> },
    /// The news the session was told.
    Heard { ids: Vec<u64> },
}

/// One run a session reported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The session, by its name if it has one.
    pub by: Option<String>,
    /// Tells apart the sessions of one test's reports, and nothing else.
    pub session: u32,
    /// The asking session's.
    pub own: bool,
    pub run: Run,
    pub passed: bool,
    /// Seconds since 1970.
    pub at: u64,
    /// The test hasn't been over since.
    pub stands: bool,
    /// The files both that session and the asking one changed.
    #[serde(default)]
    pub shared: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fixing {
    pub by: Option<String>,
    pub own: bool,
    pub cause: String,
    /// It doesn't listen, so another session can take the fix over.
    pub offline: bool,
}

/// How a test stopped failing on the default branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Over {
    /// A commit of the default branch where it is over.
    pub commit: String,
    pub by: Option<String>,
    /// The fix that landed there. None is a session that saw it pass.
    pub cause: Option<String>,
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Test {
    pub name: String,
    /// Every run kept, newest first.
    pub reports: Vec<Report>,
    pub fixing: Option<Fixing>,
    pub over: Option<Over>,
}

impl Test {
    /// One that nobody said anything of.
    #[must_use]
    pub fn unreported(name: &str) -> Self {
        Self {
            name: name.into(),
            reports: vec![],
            fixing: None,
            over: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub tests: Vec<Test>,
    /// Other failing tests whose names end as the one asked about does.
    #[serde(default)]
    pub similar: Vec<String>,
    /// Who holds the work of getting the default branch green, if anyone.
    #[serde(default)]
    pub fixer: Option<String>,
}

/// What became of a failure a session asked about, told to it once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct News {
    pub id: u64,
    pub test: String,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum What {
    /// It is over on the default branch.
    Over(Over),
    /// It also fails on the default branch, at this commit.
    Default { commit: String },
    /// Someone started fixing it.
    Fixing { by: Option<String>, cause: String },
    /// And stopped.
    Stopped { by: Option<String> },
}

/// The last part of a test's name, without its parameters: `rounds_up` in
/// `billing::rounds_up[usd]`.
#[must_use]
pub fn last_part(name: &str) -> &str {
    let whole = name.split(['[', '(']).next().unwrap_or(name);
    whole
        .rsplit(['/', ':', '#', '>'])
        .next()
        .map_or("", str::trim)
}

fn validate_name(name: &str) -> Result<(), &'static str> {
    if name.trim().is_empty() || name.trim() != name || !one_line(name, MAX_NAME) {
        return Err("a test's name is one line of up to 300 characters");
    }
    Ok(())
}

impl Operation {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Fails { test, run } => {
                validate_name(test)?;
                run.validate()
            }
            Self::Fixing { test, run, cause } => {
                validate_name(test)?;
                if cause.trim().is_empty() || !one_line(cause, MAX_CAUSE) {
                    return Err("say why it fails in one line of up to 200 characters");
                }
                run.validate()
            }
            Self::Passed { test, run, over } => {
                validate_name(test)?;
                if *over && !run.on_default() {
                    return Err("only a run on the default branch ends a failure");
                }
                run.validate()
            }
            Self::Asks { test } | Self::Release { test } => validate_name(test),
            Self::List { test } => test.as_deref().map_or(Ok(()), validate_name),
            Self::Heard { ids } if ids.len() > MAX_TESTS => Err("too much news"),
            Self::Heard { .. } => Ok(()),
        }
    }
}

#[test]
fn a_name_is_compared_by_its_last_part() {
    for (name, last) in [
        ("billing/invoice_test", "invoice_test"),
        ("//billing:invoice_test", "invoice_test"),
        ("billing::invoice::rounds_up", "rounds_up"),
        ("test_invoice.py::test_total[usd]", "test_total"),
        ("Invoice > rounds up", "rounds up"),
        ("rounds_up()", "rounds_up"),
        ("invoice", "invoice"),
    ] {
        assert_eq!(last_part(name), last);
    }
}

#[test]
fn only_a_clean_run_on_the_default_branch_ends_a_failure() {
    for (base, edited, valid) in [("a", false, true), ("a", true, false), ("b", false, false)] {
        let run = Run {
            commit: "a".repeat(40),
            base: base.repeat(40),
            edited,
        };
        let (test, over) = ("a".into(), true);
        let passed = Operation::Passed { test, run, over };
        assert_eq!(passed.validate().is_ok(), valid, "{passed:?}");
    }
}

#[test]
fn a_tests_name_is_one_short_line() {
    let long = "x".repeat(MAX_NAME + 1);
    let names = ["Invoice > rounds up", "two\nlines", " ", &long];
    let valid = names.map(|name| {
        let test = Some(name.to_owned());
        Operation::List { test }.validate().is_ok()
    });
    assert_eq!(valid, [true, false, false, false]);
}
