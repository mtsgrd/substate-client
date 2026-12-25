//! No session is needed to run a command. Where the worktree has one, the queue
//! says the job is its. A queue lives in the store of the
//! repository this computer is paired in, beside its keys.
use crate::{
    HELP, Home, args::number, fixture_mode, live::unique_id, registration::only_session_here,
};
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use substate_client::remote::{Remote, require_machine};
use substate_protocol::groups::{self, Request};
use substate_protocol::keys;

fn workspace() -> io::Result<Remote> {
    if fixture_mode()? {
        return Err(io::Error::other("queues require a live service"));
    }
    let home = Home::private()?;
    require_machine(home.path())?;
    Remote::open(home.path()).map_err(io::Error::other)
}

enum Action<'a> {
    Run { name: &'a str, limit: u32 },
    Clear { name: &'a str, job: &'a str },
}

fn action<'a>(flags: &[&'a str], command: &[OsString]) -> io::Result<Action<'a>> {
    let action = match (flags, command.is_empty()) {
        (["--queue", name, "--limit", limit] | ["--limit", limit, "--queue", name], false) => {
            Action::Run {
                name,
                limit: number(limit)?,
            }
        }
        (["--queue", name, "--clear", job], true) => Action::Clear { name, job },
        _ => return Err(io::Error::other(HELP)),
    };
    match &action {
        Action::Run { name, limit } => {
            groups::validate_name(name).map_err(io::Error::other)?;
            groups::validate_limit(*limit).map_err(io::Error::other)?;
            if command[0].is_empty() {
                return Err(io::Error::other("expected a command after --"));
            }
        }
        Action::Clear { name, job } => {
            groups::validate_name(name).map_err(io::Error::other)?;
            groups::validate_job(job).map_err(io::Error::other)?;
        }
    }
    Ok(action)
}

pub fn run(flags: &[&str], command: &[OsString]) -> io::Result<i32> {
    match action(flags, command)? {
        Action::Clear { name, job } => {
            let request = Request::Clear {
                name: name.into(),
                job: job.into(),
            };
            workspace()?.groups(&request).map_err(io::Error::other)?;
            writeln!(io::stdout(), "Cleared job {job} from queue {name}.")?;
            Ok(0)
        }
        Action::Run { name, limit } => {
            let job = unique_id().map_err(io::Error::other)?;
            let remote = workspace()?;
            let queue = name.to_owned();
            let session = only_session_here();
            let _stream = remote.admit(name, limit, &job, session, move || {
                eprintln!("substate: waiting for a slot in queue {queue}");
            })?;
            // On stderr, so the command's own output stays its own. The ID is
            // what --clear takes if this runner is lost.
            eprintln!("substate: job {job} is running in queue {name}");
            execute(command, || {
                let request = Request::Finish {
                    name: name.into(),
                    job: job.clone(),
                };
                if let Err(message) = remote.groups(&request) {
                    let key = keys::built_in_key(groups::FAMILY, name);
                    eprintln!(
                        "substate: could not confirm completion of {name} job {job} ({message}). Read {key}"
                    );
                }
            })
        }
    }
}

// Never release on drop. A failed launch is safe to release, but a failed
// wait does not prove that the child stopped. The service holds that slot.
fn execute(command: &[OsString], finish: impl FnOnce()) -> io::Result<i32> {
    let mut child = match Command::new(&command[0]).args(&command[1..]).spawn() {
        Ok(child) => child,
        Err(error) => {
            finish();
            return Err(error);
        }
    };
    let status = child.wait()?;
    finish();
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)))
}

#[test]
fn one_command_runs_in_a_queue_or_clears_an_uncertain_job() {
    let cmd = [OsString::from("true")];
    let job = unique_id().unwrap();
    assert!(matches!(
        action(&["--queue", "sim", "--limit", "2"], &cmd).unwrap(),
        Action::Run {
            name: "sim",
            limit: 2
        }
    ));
    assert!(matches!(
        action(&["--limit", "1", "--queue", "sim"], &cmd).unwrap(),
        Action::Run { limit: 1, .. }
    ));
    assert!(matches!(
        action(&["--queue", "sim", "--clear", &job], &[]).unwrap(),
        Action::Clear { .. }
    ));
    for (flags, command) in [
        (&["--queue", "sim"][..], &cmd[..]),
        (&["--queue", "sim", "--limit", "0"], &cmd),
        (&["--queue", "bad name", "--limit", "1"], &cmd),
        (&["--queue", "sim", "--limit", "1"], &[]),
        (&["--queue", "sim", "--clear", &job], &cmd),
        (&["--queue", "sim", "--clear", "bad"], &[]),
        (&["--local", "sim", "--limit", "1"], &cmd),
    ] {
        assert!(action(flags, command).is_err());
    }
    assert!(action(&["--queue", "sim", "--limit", "1"], &[OsString::new()]).is_err());
}

#[test]
fn completion_preserves_raw_arguments_and_waits_for_the_childs_exit() {
    use std::os::unix::ffi::OsStringExt;
    let tmp = tempfile::tempdir().unwrap();
    let result = tmp.path().join("result");
    let args = [
        "/bin/sh".into(),
        "-c".into(),
        r#"printf '%s|%s|%s' "$2" "$3" "$4" > "$1"; exit 37"#.into(),
        "fixture".into(),
        result.clone().into_os_string(),
        "--session".into(),
        "".into(),
        OsString::from_vec(vec![0xff, b' ']),
    ];
    let mut done = false;
    let code = execute(&args, || {
        assert_eq!(std::fs::read(result).unwrap(), b"--session||\xff ");
        done = true;
    })
    .unwrap();
    assert!(done);
    assert_eq!(code, 37);
}

#[test]
fn failed_exec_and_confirmed_signal_exit_relinquish_the_slot() {
    let killed = ["/bin/sh", "-c", "kill -TERM $$"].map(OsString::from);
    let missing = ["/nonexistent/substate-fixture".into()];
    for (command, code) in [(&missing[..], None), (&killed, Some(143))] {
        let mut finished = false;
        let exit = execute(command, || finished = true);
        assert_eq!((exit.ok(), finished), (code, true));
    }
}
