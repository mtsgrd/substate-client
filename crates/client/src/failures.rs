//! `substate fails` asks who else a test fails for, and says who fixes it.
//! Git here says which commits the runs are on and how they relate; the
//! service only hears of the test's name and the commits.
use crate::{HELP, git_setup, registration};
use std::io::{self, Write};
use std::path::PathBuf;
use substate_client::output::failures as output;
use substate_client::remote::Remote;
use substate_client::verdict::{ends, judge};
use substate_observation::{contains, default_branch, run as ran};
use substate_protocol::SessionId;
use substate_protocol::failures::{Answer, MAX_TESTS, Operation, Run};

struct Service {
    remote: Remote,
    id: SessionId,
    root: PathBuf,
    main: String,
}

impl Service {
    fn open(session: &str) -> io::Result<Self> {
        let (root, _) = git_setup::checkout()?;
        let (remote, id) = registration::connect(session, "test failures")?;
        let main = default_branch(&root).unwrap_or_else(|| "the default branch".into());
        Ok(Self {
            remote,
            id,
            root,
            main,
        })
    }

    fn ask(&self, operation: Operation) -> io::Result<Answer> {
        operation.validate().map_err(io::Error::other)?;
        self.remote.failures(&self.id, operation).map_err(|error| {
            if error == substate_client::remote::CONFLICT {
                io::Error::other(format!(
                    "not recorded: the session has ended, or this repository has {MAX_TESTS} failing tests"
                ))
            } else {
                io::Error::other(error)
            }
        })
    }

    fn holds(&self, commit: &str, of: &str) -> Option<bool> {
        contains(&self.root, commit, of)
    }

    fn fails(&self, test: &str, run: Run) -> io::Result<String> {
        let here = run.clone();
        let test = test.to_owned();
        let answer = self.ask(Operation::Fails { test, run })?;
        let first = answer.tests.first().ok_or_else(no_answer)?;
        let holds = |commit: &str, of: &str| self.holds(commit, of);
        let verdict = judge(first, &here, &holds);
        Ok(output::answered(&answer, &verdict, &here, &self.main))
    }

    fn passed(&self, test: &str, run: Run) -> io::Result<String> {
        let test = test.to_owned();
        let known = self.ask(Operation::List {
            test: Some(test.clone()),
        })?;
        let holds = |commit: &str, of: &str| self.holds(commit, of);
        let over = ends(known.tests.first(), &run, &holds);
        let here = run.clone();
        let answer = self.ask(Operation::Passed { test, run, over })?;
        let test = answer.tests.first().ok_or_else(no_answer)?;
        Ok(output::passed(
            test,
            over,
            &here.commit,
            here.on_default(),
            &self.main,
        ))
    }
}

fn no_answer() -> io::Error {
    io::Error::other("invalid test failures response")
}

/// The words `cli` makes of the command, without its session.
pub(super) fn run(words: &[&str], session: &str) -> io::Result<()> {
    let service = Service::open(session)?;
    let here = |at| ran(&service.root, at);
    let text = match words {
        [] => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            let answer = service.ask(Operation::List { test: None })?;
            output::listed(&answer.tests, &service.main, now)
        }
        [test] => service.fails(test, here(None)?)?,
        [test, "--at", commit] => service.fails(test, here(Some(commit))?)?,
        [test, "--passed"] => service.passed(test, here(None)?)?,
        [test, "--passed", "--at", commit] => service.passed(test, here(Some(commit))?)?,
        [test, "--fixing", cause] => {
            let (test, run, cause) = ((*test).to_owned(), here(None)?, (*cause).to_owned());
            let answer = service.ask(Operation::Fixing { test, run, cause })?;
            output::claimed(answer.tests.first().ok_or_else(no_answer)?)
        }
        [test, "--release"] => {
            let test = (*test).to_owned();
            service.ask(Operation::Release { test })?;
            "You aren't fixing it.\n".into()
        }
        _ => return Err(io::Error::other(HELP)),
    };
    write!(io::stdout(), "{text}")
}
