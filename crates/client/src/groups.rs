//! No session is needed to run a command. Only workspace operations open a
//! private machine configuration. They never use the local queue as a fallback.
use crate::{HELP, Home, args::number, fixture_mode, live::unique_id, local_groups};
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use substate_client::{
    output,
    remote::{Remote, require_machine},
};
use substate_protocol::groups::{self, Request};

fn workspace() -> io::Result<Remote> {
    if fixture_mode()? {
        return Err(io::Error::other("workspace groups require a live service"));
    }
    let home = Home::private()?;
    require_machine(home.path())?;
    Remote::open(home.path()).map_err(io::Error::other)
}

fn operation(words: &[&str]) -> io::Result<Request> {
    let request = match words {
        ["groups", "--workspace"] => Request::List,
        ["create-group", name, "--limit", limit] => Request::Create {
            name: (*name).into(),
            limit: number(limit)?,
            detail: None,
        },
        ["create-group", name, "--limit", limit, "--detail", detail]
        | ["create-group", name, "--detail", detail, "--limit", limit] => Request::Create {
            name: (*name).into(),
            limit: number(limit)?,
            detail: Some((*detail).into()),
        },
        ["resolve-group", name, job, "--confirm-stopped"] => Request::Resolve {
            name: (*name).into(),
            job: (*job).into(),
        },
        _ => return Err(io::Error::other(HELP)),
    };
    request.validate().map_err(io::Error::other)?;
    Ok(request)
}

pub fn manage(words: &[&str]) -> io::Result<()> {
    if words == ["groups", "--local"] {
        return local_groups::list().map_err(io::Error::other);
    }
    let request = operation(words)?;
    let records = workspace()?.groups(&request).map_err(io::Error::other)?;
    write!(io::stdout().lock(), "{}", output::groups(&records))
}

const SCOPE: &str = concat!(
    "Supply --repository OWNER/REPO and either --personal for a plain queue ",
    "or the full org/ID/NAME for a shared queue. ",
    "If a repository name has several owners, ask which owner. ",
    "If several organisations have that queue, ask which organisation. ",
    "Do not guess from the current checkout or use one choice to infer the other."
);

fn check_scope(name: &str, options: &[&str]) -> io::Result<()> {
    let repository = match options {
        ["--repository", repo, "--personal"] if !name.starts_with("org/") => *repo,
        ["--repository", repo] if name.starts_with("org/") => *repo,
        _ => return Err(io::Error::other(SCOPE)),
    };
    let checkout = substate_observation::repository_name(&std::env::current_dir()?);
    if checkout.as_deref() != Some(repository) {
        return Err(io::Error::other(format!(
            "cannot verify --repository against this checkout's tracking remote or origin. {SCOPE}"
        )));
    }
    Ok(())
}

pub fn run(flags: &[&str], command: &[OsString]) -> io::Result<i32> {
    if command.first().is_none_or(|arg| arg.is_empty()) {
        return Err(io::Error::other("expected a command after --"));
    }
    match flags {
        ["--local", name] | ["--local", name, "--limit", _] => {
            groups::validate_name(name).map_err(io::Error::other)?;
            let limit = flags.get(3).map(|s| number(s)).transpose()?;
            if let Some(n) = limit {
                groups::validate_limit(n).map_err(io::Error::other)?;
            }
            local_groups::run(name, limit, command).map_err(io::Error::other)
        }
        ["--workspace", name, options @ ..] => {
            groups::validate_name(name).map_err(io::Error::other)?;
            check_scope(name, options)?;
            let job = unique_id().map_err(io::Error::other)?;
            let remote = workspace()?;
            let _stream = remote.admit(name, &job)?;
            execute(command, || {
                let request = Request::Finish {
                    name: (*name).into(),
                    job: job.clone(),
                };
                if let Err(message) = remote.groups(&request) {
                    eprintln!(
                        "substate: could not confirm completion of {name} job {job} ({message}). Check substate groups --workspace"
                    );
                }
            })
        }
        _ => Err(io::Error::other(HELP)),
    }
}

// Never release on drop. A failed launch is safe to release, but a failed
// wait does not prove that the child stopped. The service holds that slot.
pub(super) fn execute(command: &[OsString], finish: impl FnOnce()) -> io::Result<i32> {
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
fn management_validates_creation_and_requires_explicit_stop_confirmation() {
    let create = operation(&[
        "create-group",
        "org/123/build",
        "--limit",
        "3",
        "--detail",
        "CI",
    ])
    .unwrap();
    assert_eq!(
        create,
        Request::Create {
            name: "org/123/build".into(),
            limit: 3,
            detail: Some("CI".into())
        }
    );
    let job = unique_id().unwrap();
    let resolve = operation(&["resolve-group", "build", &job, "--confirm-stopped"]).unwrap();
    assert!(matches!(resolve, Request::Resolve { job: id, .. } if id == job));
    for args in [
        &["groups"][..],
        &["create-group", "build"],
        &["create-group", "build", "--limit", "0"],
        &["create-group", "build", "--limit", "1", "--detail", "a\nb"],
        &["resolve-group", "build", &job],
        &["resolve-group", "build", "bad", "--confirm-stopped"],
    ] {
        assert!(operation(args).is_err());
    }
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
    let mut count = 0;
    let mut finish = || count += 1;
    assert!(execute(&["/nonexistent/substate-fixture".into()], &mut finish).is_err());
    let killed = ["/bin/sh".into(), "-c".into(), "kill -TERM $$".into()];
    assert_eq!(execute(&killed, &mut finish).unwrap(), 143);
    assert_eq!(count, 2);
}
