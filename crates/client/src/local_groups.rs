//! Offline, per-user concurrency groups. Neither checkout metadata nor the
//! configured machine service participates in local admission.
mod queue;

use crate::Home;
use queue::{Admission, Queue};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::process::Command;
use std::sync::mpsc;

fn home() -> io::Result<Home> {
    let path = std::env::home_dir()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| io::Error::other("expected an absolute user home"))?;
    Home::open(path.join(".substate-groups"))
}

// File locks have no wait-any operation. Only the first waiter needs
// multiple blocking waits. The CLI exits after this one job and no thread
// holds the registry lock or extends another job's exclusive ownership.
fn wait(mut files: Vec<File>) -> io::Result<()> {
    if files.len() == 1 {
        return files.pop().unwrap().lock_shared();
    }
    let (wake, ready) = mpsc::channel();
    for file in files {
        let wake = wake.clone();
        std::thread::Builder::new().spawn(move || {
            let _ = wake.send(file.lock_shared());
        })?;
    }
    drop(wake);
    ready.recv().map_err(io::Error::other)?
}

fn reserve(home: &Home, name: &str, limit: Option<u32>) -> io::Result<(String, File)> {
    let (mut ticket, waiting) = Queue::open(home)?.join(name, limit)?;
    let mut announce = io::stderr().is_terminal();
    loop {
        // Release the registry lock before blocking on a predecessor.
        let admission = Queue::open(home)?.admit(&mut ticket)?;
        match admission {
            Admission::Wait(files) => {
                if announce {
                    eprintln!("substate: waiting for local group {name}");
                    announce = false;
                }
                wait(files)?;
            }
            Admission::Launch(permit) => {
                drop(waiting);
                return Ok((ticket.id().to_owned(), permit));
            }
        }
    }
}

fn run_local(name: &str, limit: Option<u32>, command: &[OsString]) -> io::Result<i32> {
    let home = home()?;
    let (job, permit) = reserve(&home, name, limit)?;
    let result = Command::new(std::env::current_exe()?)
        .args(["--local-exec", &job])
        .args(command)
        .status();
    drop(permit);
    // Reap failed starts too. A concurrent arrival can always do this first.
    let _ = Queue::open(&home);
    Ok(result?.code().unwrap_or(1))
}

pub fn run(name: &str, limit: Option<u32>, command: &[OsString]) -> Result<i32, String> {
    run_local(name, limit, command).map_err(|e| e.to_string())
}

// A separate supervisor takes ownership before spawning. Killing the outer
// wrapper cannot free a running slot. The command never inherits the lock,
// so closing extra descriptors or launching a daemon cannot change its life.
pub fn execute(job: &str, command: &[OsString]) -> Result<i32, String> {
    let home = home().map_err(|e| e.to_string())?;
    let permit = Queue::open(&home)
        .and_then(|queue| queue.claim(job))
        .map_err(|e| e.to_string())?;
    crate::groups::execute(command, || {
        drop(permit);
        let _ = Queue::open(&home);
    })
    .map_err(|e| e.to_string())
}

pub fn list() -> Result<(), String> {
    let groups = home()
        .and_then(|home| Queue::open(&home)?.groups())
        .map_err(|e| e.to_string())?;
    let text = if groups.is_empty() {
        "No local groups.\n".to_owned()
    } else {
        substate_client::output::groups(&groups)
    };
    write!(io::stdout().lock(), "{text}").map_err(|e| e.to_string())
}
