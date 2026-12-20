//! Pin the registration before opening any response. An IPC socket tracks
//! its lifetime, even if a remote connection is idle or reconnecting.
use super::Reader;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, getppid};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use substate_client::remote::Update;
use substate_protocol::wire::{Selector, Viewer};

struct Registration {
    stream: UnixStream,
    caller: Option<Pid>,
}

impl Registration {
    fn open(reader: &Reader, graph: bool) -> io::Result<Self> {
        let caller = getppid();
        let mut stream = reader
            .home
            .connect()?
            .ok_or_else(|| io::Error::other("daemon stopped"))?;
        crate::send(
            &stream,
            &crate::Request::Observe {
                graph,
                id: substate_protocol::SessionId(reader.name.clone()),
                guard: reader.session.clone(),
                checkout: reader.checkout.clone(),
            },
        )?;
        let mut ready = [0];
        if stream.read_exact(&mut ready).is_err() || ready != [1] {
            return Err(io::Error::other("stream_unsupported or session changed"));
        }
        Ok(Self { stream, caller })
    }

    // Only check for caller exit on a timeout. No IPC, status, checks or
    // provider read is triggered by the passage of time.
    fn ready(
        &self,
        network: Option<&UnixStream>,
        verify: &impl Fn() -> io::Result<()>,
    ) -> io::Result<bool> {
        let stdout = io::stdout();
        let timeout = Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        let mut monitor_output = true;
        loop {
            let mut fds = vec![PollFd::new(&self.stream, PollFlags::IN)];
            if let Some(stream) = &network {
                fds.push(PollFd::new(stream, PollFlags::IN));
            }
            if monitor_output {
                fds.push(PollFd::new(&stdout, PollFlags::HUP | PollFlags::ERR));
            }
            poll(&mut fds, Some(&timeout))?;
            if self.caller != getppid() {
                return Ok(false);
            }
            if monitor_output {
                let flags = fds.pop().unwrap().revents();
                if flags.intersects(PollFlags::HUP | PollFlags::ERR) {
                    return Ok(false);
                }
                // /dev/null reports POLLNVAL on macOS.
                monitor_output = !flags.contains(PollFlags::NVAL);
            }
            if !fds[0].revents().is_empty() {
                let mut hints = [0; 4096];
                let count = (&self.stream).read(&mut hints)?;
                if count == 0 {
                    return Ok(false);
                }
                if hints[..count].iter().any(|byte| *byte != 1) {
                    return Err(io::Error::other("registration unavailable"));
                }
                // A remote viewer needs only the Git revision check. The
                // network stream itself supplies changes to status values.
                verify()?;
                if network.is_none() {
                    return Ok(true);
                }
            }
            if let Some(mut pipe) = network
                && !fds[1].revents().is_empty()
            {
                pipe.read_exact(&mut [0])?;
                return Ok(true);
            }
        }
    }
}

impl Reader {
    pub(super) fn follow(
        &self,
        selector: Selector,
        print: impl FnMut(Update) -> io::Result<()>,
    ) -> io::Result<()> {
        self.follow_checked(selector, || Ok(()), print)
    }

    pub(crate) fn follow_checked(
        &self,
        selector: Selector,
        verify: impl Fn() -> io::Result<()>,
        mut print: impl FnMut(Update) -> io::Result<()>,
    ) -> io::Result<()> {
        let registration = Registration::open(self, matches!(selector, Selector::Statuses(_)))?;
        let Some(remote) = &self.remote else {
            loop {
                let read = |key: &str| self.status(key).map_err(io::Error::other);
                let update = match &selector {
                    Selector::Status(key) => Update::Status(read(key)?.map(Box::new)),
                    Selector::Statuses(keys) => Update::Statuses(
                        keys.iter()
                            .map(|key| read(key))
                            .collect::<io::Result<_>>()?,
                    ),
                    Selector::Checks(_) => {
                        return Err(io::Error::other("checks require a configured workspace"));
                    }
                };
                verify()?;
                print(update)?;
                if !registration.ready(None, &verify)? {
                    return Ok(());
                }
            }
        };
        let mut delay = 1;
        loop {
            let request = Viewer {
                session: self.session.clone(),
                selector: selector.clone(),
            };
            // Only signal readiness after a complete frame. A stalled stdout
            // can hold one update here without blocking the shared daemon.
            let (socket, mut wake) = UnixStream::pair()?;
            let (tx, rx) = mpsc::sync_channel(1);
            let connection = remote.watch(request, move |row| {
                tx.send(row).is_ok() && wake.write_all(&[1]).is_ok()
            })?;
            loop {
                if !registration.ready(Some(&socket), &verify)? {
                    return Ok(());
                }
                match rx.recv().map_err(io::Error::other)? {
                    Ok(update) => {
                        delay = 1;
                        verify()?;
                        print(update)?;
                    }
                    Err("service unavailable") => break,
                    Err(message) => return Err(io::Error::other(message)),
                }
            }
            drop(connection);
            if !super::connected(&io::stdout(), registration.caller, delay)? || !self.active()? {
                return Ok(());
            }
            delay = (delay * 2).min(16);
        }
    }
}
