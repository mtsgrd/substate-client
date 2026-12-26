//! Install only the verified CLI. In-flight listeners keep their existing
//! daemon and sockets. Its next cold start picks up the new executable,
//! unless the client updated itself (`background`), which restarts it.
use crate::{Home, Request, exchange, live::unique_id};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{ED25519, UnparsedPublicKey};
use std::collections::BTreeSet;
use std::env;
use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use substate_client::remote::{DAEMON_LOCK, UPDATES};

mod background;
pub(super) use background::{AUTO, SETTLE, auto, choose, released, settle, started};

const INSTALLER: &str = include_str!("../../../install.sh");
const CURRENT: &str = env!("CARGO_PKG_VERSION");
// Bump before incompatible changes to the socket, checkpoints or pairing.
// Both the candidate and any resident daemons must explicitly agree.
pub(super) const PROTOCOL: &str = "substate-runtime-1";

// Both job wrappers and local supervisors hold this until their children
// exit. File locks follow this installation across checkouts and homes.
pub(super) fn job() -> io::Result<File> {
    let executable = File::open(env::current_exe()?)?;
    executable.lock_shared()?;
    Ok(executable)
}

fn version(text: &str) -> io::Result<[u64; 3]> {
    let invalid = || io::Error::other("invalid release version");
    let mut parts = text.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next().ok_or_else(invalid)?;
        *number = part.parse().map_err(|_| invalid())?;
        if number.to_string() != part {
            return Err(invalid());
        }
    }
    if parts.next().is_some() {
        return Err(invalid());
    }
    Ok(numbers)
}

fn installer(directory: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", INSTALLER, "substate update"])
        .env("SUBSTATE_INSTALL_DIR", directory)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit());
    cmd
}

fn release(directory: &Path) -> io::Result<String> {
    let output = installer(directory).arg("--print-version").output()?;
    if !output.status.success() {
        return Err(io::Error::other("unable to check for a release"));
    }
    let text = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    Ok(text.trim_end_matches('\n').to_owned())
}

// An Ed25519 SubjectPublicKeyInfo is this header and then the key.
const SPKI: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn spki(text: &str) -> io::Result<[u8; 32]> {
    STANDARD
        .decode(text)
        .ok()
        .and_then(|der| der.strip_prefix(&SPKI).map(<[u8]>::to_vec))
        .and_then(|key| key.try_into().ok())
        .ok_or_else(|| io::Error::other("invalid release key"))
}

// The installer declares the release key once. Test builds may replace it
// so fixtures can sign. Release builds (-c opt) never read the variable.
pub(super) fn release_key() -> io::Result<[u8; 32]> {
    #[cfg(debug_assertions)]
    if let Ok(key) = env::var("SUBSTATE_RELEASE_KEY") {
        return spki(&key);
    }
    let line = INSTALLER.lines().find_map(|line| line.strip_prefix("key="));
    spki(line.ok_or_else(|| io::Error::other("missing release key"))?)
}

fn signed(key: [u8; 32], sums: &[u8], signature: &[u8]) -> io::Result<()> {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(sums, signature)
        .map_err(|_| io::Error::other("release signature mismatch, current client unchanged"))
}

struct Download(PathBuf);

impl Drop for Download {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Download {
    fn verified(directory: &Path, target: &str) -> io::Result<Self> {
        let nonce = unique_id().map_err(io::Error::other)?;
        let path = directory.join(format!(".substate-update-{nonce}"));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let stage = Self(path);
        // Pin every fetch to the same release even if latest moves. Check
        // the signed checksums here, then reuse the installer's archive
        // checksum, code signing and version checks.
        if !installer(&stage.0)
            .env("SUBSTATE_VERSION", target)
            .arg("--fetch-sums")
            .stdout(Stdio::null())
            .status()?
            .success()
        {
            return Err(io::Error::other("unable to fetch the release checksums"));
        }
        let sums = stage.0.join("SHA256SUMS");
        let signature = fs::read(stage.0.join("SHA256SUMS.sig"))?;
        signed(release_key()?, &fs::read(&sums)?, &signature)?;
        if !installer(&stage.0)
            .env("SUBSTATE_VERSION", target)
            .env("SUBSTATE_RELEASE_SUMS", &sums)
            .stdout(Stdio::null())
            .status()?
            .success()
        {
            return Err(io::Error::other("update failed, current client unchanged"));
        }
        Ok(stage)
    }
}

/// Whether only this user can change what `meta` describes: it is theirs,
/// and neither its group nor others may write to it.
pub(super) fn trusted(meta: &fs::Metadata) -> bool {
    meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0
}

fn same(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

/// Where this client is installed: the folder it runs from, wherever the
/// installer put it, unless `SUBSTATE_INSTALL_DIR` names another.
fn installation() -> io::Result<PathBuf> {
    let running = env::current_exe()?;
    let dir = match env::var_os("SUBSTATE_INSTALL_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => running
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::other("expected an install directory"))?,
    };
    if !dir.is_absolute() {
        return Err(io::Error::other("expected an absolute install directory"));
    }
    let path = dir.join("substate");
    let managed = || {
        io::Error::other(
            "a package manager or another tool installed this copy of substate: update it with that",
        )
    };
    // Homebrew, Nix and Bazel own their copies, however writable they look.
    if packaged(&running.canonicalize()?) {
        return Err(managed());
    }
    let folder = dir.symlink_metadata().map_err(|_| managed())?;
    let file = path.symlink_metadata().map_err(|_| managed())?;
    if !folder.is_dir()
        || !trusted(&folder)
        || !file.is_file()
        || !trusted(&file)
        || !same(&file, &env::current_exe()?.metadata()?)
    {
        return Err(managed());
    }
    Ok(path)
}

fn packaged(path: &Path) -> bool {
    path.starts_with("/nix/store")
        || path.components().any(|part| {
            ["Cellar", "bazel-out"]
                .iter()
                .any(|dir| part.as_os_str() == *dir)
        })
}

fn daemons(base: &Path) -> io::Result<BTreeSet<String>> {
    let mut versions = BTreeSet::new();
    for home in Home::installed(base)? {
        versions.extend(daemon(&home)?);
    }
    Ok(versions)
}

/// The version of the daemon that runs in this home, if one does.
fn daemon(home: &Home) -> io::Result<Option<String>> {
    let Some(stream) = home.connect()? else {
        // A daemon mid-startup must not be mistaken for a stopped one.
        if home.path().join(DAEMON_LOCK).try_exists()? {
            home.lock_file(DAEMON_LOCK)?.try_lock()?;
        }
        return Ok(None);
    };
    let timeout = Some(Duration::from_secs(3));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    let mut reply = Vec::new();
    exchange(stream, Request::Compatibility, &mut reply)?;
    let text = String::from_utf8(reply).map_err(io::Error::other)?;
    let running = text
        .strip_prefix(PROTOCOL)
        .and_then(|s| s.strip_prefix(' '))
        .ok_or_else(|| io::Error::other("incompatible daemon"))?;
    version(running)?;
    Ok(Some(running.to_owned()))
}

fn compatible(candidate: &Path) -> bool {
    Command::new(candidate)
        .arg("--update-protocol")
        .env_clear()
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout == format!("{PROTOCOL}\n").as_bytes())
}

fn stage(path: &Path, candidate: &Path, reason: &str) -> io::Result<()> {
    let next = path.with_extension("next");
    if !staged(&next, candidate)? {
        fs::hard_link(candidate, &next)?;
    }
    println!(
        "Staged at {}. {reason} Current client unchanged.",
        next.display()
    );
    Ok(())
}

// Only an identical regular file can be a retry. Never execute an existing
// .next, even on retry: switch from the fresh private download instead.
fn staged(next: &Path, candidate: &Path) -> io::Result<bool> {
    match next.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(meta)
            if meta.is_file()
                && trusted(&meta)
                && meta.len() == candidate.metadata()?.len()
                && fs::read(next)? == fs::read(candidate)? =>
        {
            Ok(true)
        }
        Ok(_) => Err(io::Error::other(
            "move the existing substate.next aside first",
        )),
    }
}

fn backup(path: &Path) -> io::Result<PathBuf> {
    let mut backup = path.with_extension("previous");
    if let Err(e) = fs::hard_link(path, &backup) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e);
        }
        let nonce = unique_id().map_err(io::Error::other)?;
        backup = path.with_extension(format!("previous-{nonce}"));
        fs::hard_link(path, &backup)?;
    }
    Ok(backup)
}

/// Put the candidate in the client's place, and say where the former is.
fn switch(active: &File, path: &Path, candidate: &Path) -> io::Result<PathBuf> {
    if !same(&active.metadata()?, &path.symlink_metadata()?) {
        return Err(io::Error::other("installation changed during update"));
    }
    let backup = backup(path)?;
    if let Err(e) = fs::rename(candidate, path) {
        let _ = fs::remove_file(backup);
        return Err(e);
    }
    Ok(backup)
}

fn activate(
    active: &File,
    path: &Path,
    candidate: &Path,
    base: &Path,
    target: &str,
) -> io::Result<()> {
    match active.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return stage(
                path,
                candidate,
                "A job or update is active. Retry when it finishes.",
            );
        }
        Err(e) => return Err(e.into()),
    }
    if !compatible(candidate) {
        return stage(path, candidate, "The release requires a manual upgrade.");
    }
    let Ok(running) = daemons(base) else {
        return stage(
            path,
            candidate,
            "Cannot confirm daemon compatibility. Upgrade manually.",
        );
    };
    let next = path.with_extension("next");
    let retry = staged(&next, candidate)?;
    let backup = switch(active, path, candidate)?;
    if retry {
        let _ = fs::remove_file(next);
    }
    println!(
        "Installed substate {target}. Rollback copy at {}.",
        backup.display()
    );
    show_daemons(running, target);
    Ok(())
}

fn show_daemons(running: BTreeSet<String>, target: &str) {
    for v in running {
        if v == target {
            println!("Running daemon {v} keeps listeners.");
        } else {
            println!(
                "Running daemon {v} keeps listeners. Run substate daemon restart to use {target} now; listeners reconnect."
            );
        }
    }
}

pub(super) fn run() -> io::Result<()> {
    let path = installation()?;
    let active = File::open(&path)?;
    let dir = path.parent().expect("installation has a directory");
    let target = release(dir)?;
    if version(&target)? <= version(CURRENT)? {
        println!("Already up to date (substate {CURRENT}).");
        if let Ok(running) = daemons(&Home::base_path()?) {
            show_daemons(running, CURRENT);
        }
        return Ok(());
    }
    let download = Download::verified(dir, &target)?;
    activate(
        &active,
        &path,
        &download.0.join("substate"),
        &Home::base_path()?,
        &target,
    )
}

#[cfg(test)]
pub(crate) mod tests;
