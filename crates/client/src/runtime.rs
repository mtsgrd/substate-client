//! One local daemon per pairing. Only a lock holder may replace a stale socket.
use std::env;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use substate_client::remote::{
    CHECKPOINT, DAEMON_LOCK, KEY_VARIABLE, LOCAL, PREFIX_LEN, STARTUP_LOCK, configured, owner_only,
    paired_repository, valid_prefix,
};
use substate_protocol::RepositoryId;

pub struct Home(PathBuf, bool);

const ROUTE: &str = "r-";
/// What a setting's file holds once it is off.
pub const OFF: &str = "off";
/// Left by `daemon stop` until a daemon starts again.
const STOPPED: &str = "stopped";

/// How long a killed daemon may take to go. Linux can let its listeners go
/// before its socket and its lock.
pub(super) const GOING: Duration = Duration::from_secs(5);
/// How often to look whether it has.
pub(super) const LOOK: Duration = Duration::from_millis(10);

/// What a listener that lost its daemon found.
pub(super) enum Revival {
    Running(UnixStream),
    Started(UnixStream),
    Stopped,
    Down,
}

/// The installed executable, for the daemon to run. After an update has
/// replaced this process's file, Linux names it "PATH (deleted)": the
/// path then holds the update, as on macOS.
pub(super) fn installed() -> io::Result<PathBuf> {
    let path = env::current_exe()?;
    Ok(
        match path.as_os_str().as_bytes().strip_suffix(b" (deleted)") {
            Some(path) => PathBuf::from(OsStr::from_bytes(path)),
            None => path,
        },
    )
}

fn prefix(current: &RepositoryId) -> io::Result<&str> {
    current
        .0
        .strip_prefix("local-")
        .and_then(|id| id.get(..PREFIX_LEN))
        .filter(|id| valid_prefix(id))
        .ok_or_else(|| io::Error::other("invalid local repository ID"))
}

impl Home {
    pub fn private() -> io::Result<Self> {
        Self::select(false)
    }

    pub fn select(bare_start: bool) -> io::Result<Self> {
        let home = Self::base()?;
        if crate::fixture_mode()? {
            return Ok(home);
        }
        let first = paired_repository(home.path())?;
        let Ok((root, current)) = substate_observation::discover(env::current_dir()?) else {
            return Ok(home);
        };
        if bare_start {
            home.outside(&root)?;
        }
        if let Some(first) = first {
            return home.route(&first, &current, false);
        }
        // Never reinterpret a partially configured or previously connected
        // service as an offline workspace.
        if configured(home.path())? {
            return Ok(home);
        }
        let path = home.0.join(format!("{LOCAL}{}", prefix(&current)?));
        if bare_start || path.try_exists()? {
            return Ok(Self::open(path)?.embedded());
        }
        Ok(home)
    }

    /// Credentials never go where a commit could take them.
    pub fn outside(&self, root: &std::path::Path) -> io::Result<()> {
        if self.0.canonicalize()?.starts_with(root) {
            return Err(io::Error::other(
                "choose a private SUBSTATE_HOME outside the worktree",
            ));
        }
        Ok(())
    }

    pub fn embedded(mut self) -> Self {
        self.1 = true;
        self
    }

    pub fn is_embedded(&self) -> bool {
        self.1
    }

    // Pairing changes how every checkout finds its socket. Do not orphan
    // running local observers when the first machine credential is saved.
    pub fn local_guard(&self) -> io::Result<File> {
        let base = Self::open(
            self.0
                .parent()
                .ok_or_else(|| io::Error::other("missing base"))?
                .to_owned(),
        )?;
        let file = base.lock_file(DAEMON_LOCK)?;
        file.try_lock_shared()?;
        if configured(base.path())? {
            return Err(io::Error::other("service configuration changed"));
        }
        Ok(file)
    }

    pub fn for_repository(self, current: &RepositoryId) -> io::Result<Self> {
        if let Some(first) = paired_repository(self.path())? {
            return self.route(&first, current, true);
        }
        Ok(self)
    }

    // Leave the original credentials, checkpoint and running daemon in place.
    // Keep socket paths short and check the full Git identity before reuse.
    fn route(self, first: &RepositoryId, current: &RepositoryId, login: bool) -> io::Result<Self> {
        if first == current {
            return Ok(self);
        }
        let prefix = prefix(current)?;
        let path = self.0.join(format!("{ROUTE}{prefix}"));
        if !login && !path.try_exists()? {
            return Err(io::Error::other("run substate login in this Git worktree"));
        }
        let home = Self::open(path)?;
        if let Some(bound) = paired_repository(home.path())?
            && bound != *current
        {
            return Err(io::Error::other(
                "another repository uses this directory, choose a separate SUBSTATE_HOME",
            ));
        }
        Ok(home)
    }

    /// Whether a pairing or a session already uses this repository.
    pub fn set_up(&self, current: &RepositoryId) -> io::Result<bool> {
        if paired_repository(self.path())?.as_ref() == Some(current) {
            return Ok(true);
        }
        let prefix = prefix(current)?;
        Ok(self.0.join(format!("{ROUTE}{prefix}")).try_exists()?
            || self.0.join(format!("{LOCAL}{prefix}")).try_exists()?)
    }

    /// The home this one is in: a repository's own directory is inside the
    /// one that all of them share.
    pub fn shared(self) -> io::Result<Self> {
        let routed = self.is_local() || self.named(ROUTE);
        match self.0.parent() {
            Some(base) if routed => Self::open(base.to_owned()),
            _ => Ok(self),
        }
    }

    /// Whether its sessions live only in its daemon's memory.
    pub fn is_local(&self) -> bool {
        self.named(LOCAL)
    }

    fn named(&self, kind: &str) -> bool {
        self.0
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_prefix(kind))
            .is_some_and(valid_prefix)
    }

    /// Whether `substate titles off`, or the like for another setting, was
    /// said on this computer.
    pub fn off(&self, setting: &str) -> io::Result<bool> {
        match fs::read_to_string(self.0.join(setting)) {
            Ok(text) => Ok(text.trim_end() == OFF),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Turn a setting on, as it is until someone turns it off, or off.
    pub fn turn(&self, setting: &str, on: bool) -> io::Result<()> {
        let file = self.0.join(setting);
        if !on {
            return fs::write(file, format!("{OFF}\n"));
        }
        match fs::remove_file(file) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn base() -> io::Result<Self> {
        Self::open(Self::base_path()?)
    }

    pub fn base_path() -> io::Result<PathBuf> {
        env::var_os("SUBSTATE_HOME")
            .map(PathBuf::from)
            .or_else(|| env::home_dir().map(|dir| dir.join(".substate")))
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| io::Error::other("expected an absolute Substate home"))
    }

    // A client install is shared by the original pairing and every routed
    // repository in this home. An offline update must not create a pairing.
    pub fn installed(base: &std::path::Path) -> io::Result<Vec<Self>> {
        if !base.try_exists()? {
            return Ok(vec![]);
        }
        let mut homes = vec![Self::open(base.to_owned())?];
        for entry in fs::read_dir(base)? {
            let path = entry?.path();
            if path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(|s| s.strip_prefix(ROUTE).or_else(|| s.strip_prefix(LOCAL)))
                .is_some_and(valid_prefix)
            {
                homes.push(Self::open(path)?);
            }
        }
        Ok(homes)
    }

    pub fn open(path: PathBuf) -> io::Result<Self> {
        match DirBuilder::new().mode(0o700).create(&path) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let meta = path.symlink_metadata()?;
        if !meta.is_dir() || !owner_only(&meta) {
            return Err(io::Error::other(
                "Substate home must be a private directory owned by you (0700)",
            ));
        }
        Ok(Self(path, false))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }

    pub fn lock_file(&self, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .mode(0o600)
            .write(true)
            .open(self.0.join(name))
    }

    pub fn checkpoint(&self, fixture: bool) -> PathBuf {
        self.0.join(if fixture { "login.json" } else { CHECKPOINT })
    }

    fn socket(&self) -> PathBuf {
        self.0.join("daemon.sock")
    }

    pub(super) fn connect(&self) -> io::Result<Option<UnixStream>> {
        match UnixStream::connect(self.socket()) {
            Ok(stream) => Ok(Some(stream)),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    // Serialize the cold start across CLI processes. This lock is never held
    // while waiting for delivery. The separate owner lock survives the CLI.
    pub fn client(&self, start: bool) -> io::Result<Option<UnixStream>> {
        self.open_client(start, false)
    }

    pub fn restart(&self) -> io::Result<Option<UnixStream>> {
        self.open_client(true, true)
    }

    /// The daemon `daemon stop` asks to stop. It leaves a mark first, so its
    /// listeners exit rather than start it again; the next daemon clears it.
    pub fn stop(&self) -> io::Result<Option<UnixStream>> {
        let startup = self.lock_file(STARTUP_LOCK)?;
        startup.lock()?;
        let stream = self.connect()?;
        if stream.is_some() && !self.is_embedded() {
            self.lock_file(STOPPED)?;
        }
        Ok(stream)
    }

    /// For a listener whose daemon went: the one a restart or another
    /// listener started, or one it starts itself if `start`.
    pub(super) fn revive(&self, start: bool) -> io::Result<Revival> {
        let startup = self.lock_file(STARTUP_LOCK)?;
        startup.lock()?;
        if let Some(stream) = self.connect()? {
            return Ok(Revival::Running(stream));
        }
        if self.0.join(STOPPED).try_exists()? {
            return Ok(Revival::Stopped);
        }
        if !start {
            return Ok(Revival::Down);
        }
        self.launch().map(Revival::Started)
    }

    fn open_client(&self, start: bool, restart: bool) -> io::Result<Option<UnixStream>> {
        let startup = self.lock_file(STARTUP_LOCK)?;
        startup.lock()?;
        // Keep the lock across both halves of a restart. Disconnected
        // listeners wait here for the new socket without starting a daemon
        // themselves or racing the upgraded executable.
        if let Some(stream) = self.connect()? {
            if !restart {
                return Ok(Some(stream));
            }
            crate::exchange(stream, crate::Request::Stop, io::sink())?;
        }
        if !start {
            return Ok(None);
        }
        self.launch().map(Some)
    }

    // Start the daemon, with the startup lock held.
    fn launch(&self) -> io::Result<UnixStream> {
        if !self.is_embedded() && !crate::fixture_mode()? {
            substate_client::remote::require_machine(self.path())?;
        }
        self.wait_for_owner()?;
        let mut child = Command::new(installed()?)
            .arg(if self.is_embedded() {
                "--serve-local"
            } else {
                "--serve"
            })
            .env_clear()
            .envs(
                [
                    "SUBSTATE_FIXTURE",
                    "SUBSTATE_MODE",
                    "PATH",
                    "HOME",
                    // A container paused past its token's day joins again.
                    KEY_VARIABLE,
                ]
                .into_iter()
                .filter_map(|name| env::var_os(name).map(|value| (name, value))),
            )
            .env("SUBSTATE_HOME", &self.0)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(stream) = self.connect()? {
                return Ok(stream);
            }
            if child.try_wait()?.is_some() {
                return Err(io::Error::other(
                    "daemon failed to start, check the socket and checkpoint",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "daemon startup timed out",
                ));
            }
            std::thread::sleep(LOOK);
        }
    }

    // A killed daemon's socket can stop answering before its lock is free,
    // and the next daemon only tries the lock once. One that never lets go
    // is that daemon's error to report.
    fn wait_for_owner(&self) -> io::Result<()> {
        let owner = self.lock_file(DAEMON_LOCK)?;
        let deadline = Instant::now() + GOING;
        while let Err(error) = owner.try_lock() {
            match error {
                TryLockError::WouldBlock if Instant::now() < deadline => std::thread::sleep(LOOK),
                TryLockError::WouldBlock => break,
                TryLockError::Error(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn bind(&self) -> io::Result<Bound> {
        let owner = self.lock_file(DAEMON_LOCK)?;
        owner.try_lock()?;
        let path = self.socket();
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_socket() && self.connect()?.is_none() => {
                fs::remove_file(&path)?
            }
            Ok(_) => return Err(io::Error::other("socket path in use")),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let bound = Bound {
            listener: UnixListener::bind(&path)?,
            path,
            owner,
        };
        fs::set_permissions(&bound.path, Permissions::from_mode(0o600))?;
        bound.listener.set_nonblocking(true)?;
        match fs::remove_file(self.0.join(STOPPED)) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        Ok(bound)
    }
}

pub struct Bound {
    pub listener: UnixListener,
    path: PathBuf,
    owner: File,
}

impl Drop for Bound {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // A concurrent fork can retain the descriptor until exec. Release
        // ownership now so an immediate restart can bind the new socket.
        let _ = self.owner.unlock();
    }
}

#[cfg(test)]
fn taken(home: &Home) -> bool {
    matches!(home.bind(), Err(e) if e.kind() == ErrorKind::WouldBlock)
}

#[test]
fn a_home_has_one_owner_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let _bound = home.bind().unwrap();
    assert!(taken(&home));
}

#[test]
fn restart_while_a_child_still_has_the_owner_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(dir.path().join("home")).unwrap();
    let bound = home.bind().unwrap();
    let inherited = bound.owner.try_clone().unwrap();
    drop(bound);
    let _restarted = home.bind().unwrap();
    drop(inherited);
    assert!(taken(&home));
}
