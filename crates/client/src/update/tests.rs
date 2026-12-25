use super::*;
use std::io::BufReader;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;

#[path = "../../../../tests/fixtures/executable.rs"]
mod executable;

// Exercise the switch boundary after verification. Release builds have no
// signing bypass. The integration suite exercises its actual installer.
pub(crate) struct Install {
    pub path: PathBuf,
    pub candidate: PathBuf,
}

impl Install {
    pub fn new(dir: &Path) -> Self {
        let path = dir.join("substate");
        let candidate = dir.join("download");
        fs::write(&path, "original").unwrap();
        executable::script(&candidate, &format!("#!/bin/sh\necho {PROTOCOL}\n"));
        Self { path, candidate }
    }

    /// What it holds now, or one beside it with this extension.
    fn held(&self, extension: &str) -> Option<String> {
        fs::read_to_string(self.path.with_extension(extension)).ok()
    }

    pub fn apply(&self, base: &Path) -> io::Result<()> {
        activate(
            &File::open(&self.path)?,
            &self.path,
            &self.candidate,
            base,
            "1.0.0",
        )
    }
}

/// What the installed client holds before any update.
const ORIGINAL: Option<&str> = Some("original");

/// The update, as `Install::new` downloads it.
fn update() -> Option<String> {
    Some(format!("#!/bin/sh\necho {PROTOCOL}\n"))
}

#[test]
fn an_upgrade_leaves_an_earlier_backup_and_makes_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::new(dir.path());
    fs::write(install.path.with_extension("previous"), "earlier").unwrap();
    install.apply(&dir.path().join("unused")).unwrap();
    let backup = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("substate.previous-"));
    assert_eq!(install.held(""), update());
    assert_eq!(install.held("previous").as_deref(), Some("earlier"));
    assert_eq!(fs::read_to_string(backup.unwrap()).unwrap(), "original");
}

/// One whose update was staged, because a job was running it.
fn staged(dir: &Path) -> Install {
    let install = Install::new(dir);
    let lease = File::open(&install.path).unwrap();
    lease.lock_shared().unwrap();
    install.apply(&dir.join("unused")).unwrap();
    // Another test can fork while this descriptor is open.
    lease.unlock().unwrap();
    // The retry downloads it again.
    fs::remove_file(&install.candidate).unwrap();
    executable::copy(&install.path.with_extension("next"), &install.candidate);
    install
}

#[test]
fn an_update_is_staged_while_a_job_runs() {
    let dir = tempfile::tempdir().unwrap();
    let install = staged(dir.path());
    assert_eq!(install.held("").as_deref(), ORIGINAL);
    assert_eq!(install.held("next"), update());
    assert_eq!(install.held("previous"), None);
}

#[test]
fn a_retry_uses_the_fresh_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let install = staged(dir.path());
    let stage = install.path.with_extension("next").metadata().unwrap();
    install.apply(&dir.path().join("unused")).unwrap();
    let held = ["", "next", "previous"].map(|name| install.held(name));
    assert_eq!(held, [update(), None, ORIGINAL.map(Into::into)]);
    assert!(!same(&stage, &install.path.metadata().unwrap()));
}

/// Whether this asks another repository's daemon for its version, which it
/// answers as one of an old release would.
fn asked(base: &Path, act: impl FnOnce() + Send) -> bool {
    let other = Home::open(base.join("r-123456789abc")).unwrap();
    let socket = UnixListener::bind(other.path().join("daemon.sock")).unwrap();
    std::thread::scope(|scope| {
        let client = scope.spawn(act);
        let (stream, _) = socket.accept().unwrap();
        let limit = Duration::from_secs(3);
        stream.set_read_timeout(Some(limit)).unwrap();
        let mut text = String::new();
        std::io::BufRead::read_line(&mut BufReader::new(&stream), &mut text).unwrap();
        crate::send(&stream, &crate::Reply::Text("old 0.1.1".into())).unwrap();
        client.join().unwrap();
        matches!(serde_json::from_str(&text), Ok(Request::Compatibility))
    })
}

#[test]
fn a_legacy_daemon_in_another_repository_prevents_the_switch() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::new(dir.path());
    let base = Home::open(dir.path().join("private")).unwrap();
    let asked = asked(base.path(), || install.apply(base.path()).unwrap());
    let held = ["", "next", "previous"].map(|name| install.held(name));
    assert_eq!(held, [ORIGINAL.map(Into::into), update(), None]);
    assert!(asked);
}

/// One whose update can't say which daemons it works with.
fn incompatible(dir: &Path) -> Install {
    let install = Install::new(dir);
    fs::write(&install.candidate, "#!/bin/sh\necho unsupported\n").unwrap();
    install
}

#[test]
fn an_incompatible_update_is_staged_and_never_activated() {
    let dir = tempfile::tempdir().unwrap();
    let install = incompatible(dir.path());
    install.apply(&dir.path().join("absent")).unwrap();
    assert_eq!(
        install.held("next"),
        fs::read_to_string(&install.candidate).ok()
    );
    assert_eq!(install.held("").as_deref(), ORIGINAL);
}

#[test]
fn an_update_is_never_staged_over_something_else() {
    let dir = tempfile::tempdir().unwrap();
    let install = incompatible(dir.path());
    let next = install.path.with_extension("next");
    symlink("missing", &next).unwrap();
    assert!(install.apply(&dir.path().join("absent")).is_err());
    assert!(next.is_symlink());
}

#[test]
fn the_installer_declares_a_valid_release_key() {
    let line = INSTALLER.lines().find_map(|line| line.strip_prefix("key="));
    spki(line.unwrap()).unwrap();
}

/// A new key: what signs with it, and what checks that.
fn key() -> (ring::signature::Ed25519KeyPair, [u8; 32]) {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let der = [&SPKI[..], pair.public_key().as_ref()].concat();
    (pair, spki(&STANDARD.encode(der)).unwrap())
}

#[test]
fn only_the_release_key_can_sign_the_checksums() {
    let sums = b"0000  substate-client-1.0.0-linux-x86_64.tar.gz\n";
    let ((release, public), (_, other)) = (key(), key());
    let signature = release.sign(sums);
    let signature = signature.as_ref();
    assert!(signed(public, sums, signature).is_ok());
    assert!(signed(other, sums, signature).is_err());
    assert!(signed(public, b"1111  substate", signature).is_err());
    assert!(signed(public, sums, &signature[1..]).is_err());
}

#[test]
fn a_release_key_of_another_kind_is_refused() {
    assert!(spki("AAAA").is_err());
}
