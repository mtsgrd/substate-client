use super::*;
use std::io::BufReader;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;

// Exercise the switch boundary after verification. No signing bypass is
// present in the CLI. The integration suite exercises its actual installer.
pub(crate) struct Install {
    pub path: PathBuf,
    pub candidate: PathBuf,
}

impl Install {
    pub fn new(dir: &Path) -> Self {
        let path = dir.join("substate");
        let candidate = dir.join("download");
        fs::write(&path, "original").unwrap();
        fs::write(&candidate, format!("#!/bin/sh\necho {PROTOCOL}\n")).unwrap();
        fs::set_permissions(&candidate, fs::Permissions::from_mode(0o755)).unwrap();
        Self { path, candidate }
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

#[test]
fn previous_backups_survive_another_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::new(dir.path());
    let previous = install.path.with_extension("previous");
    fs::write(&previous, "earlier backup").unwrap();
    let new = fs::read(&install.candidate).unwrap();
    install.apply(&dir.path().join("unused")).unwrap();
    assert_eq!(fs::read(&install.path).unwrap(), new);
    assert_eq!(fs::read(&previous).unwrap(), b"earlier backup");
    let rollback = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("substate.previous-")
        })
        .unwrap();
    fs::rename(rollback, &install.path).unwrap();
    assert_eq!(fs::read(&install.path).unwrap(), b"original");
}

#[test]
fn a_job_stages_the_update_and_retry_uses_the_fresh_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::new(dir.path());
    let home = dir.path().join("unused");
    let lease = File::open(&install.path).unwrap();
    lease.lock_shared().unwrap();
    install.apply(&home).unwrap();
    let next = install.path.with_extension("next");
    let bytes = fs::read(&next).unwrap();
    assert_eq!(fs::read(&install.path).unwrap(), b"original");
    assert!(!install.path.with_extension("previous").exists());
    // Another test can fork while this descriptor is open.
    lease.unlock().unwrap();
    drop(lease);
    fs::remove_file(&install.candidate).unwrap();
    fs::copy(&next, &install.candidate).unwrap();
    let old_stage = next.metadata().unwrap();
    install.apply(&home).unwrap();
    assert!(!next.exists());
    assert!(!same(&old_stage, &install.path.metadata().unwrap()));
    assert_eq!(fs::read(&install.path).unwrap(), bytes);
    assert_eq!(
        fs::read(install.path.with_extension("previous")).unwrap(),
        b"original"
    );
}

#[test]
fn a_legacy_daemon_in_another_repository_prevents_the_switch() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::new(dir.path());
    let base = Home::open(dir.path().join("private")).unwrap();
    let other = Home::open(base.path().join("r-123456789abc")).unwrap();
    let socket = UnixListener::bind(other.path().join("daemon.sock")).unwrap();
    std::thread::scope(|scope| {
        let client = scope.spawn(|| install.apply(base.path()));
        let (stream, _) = socket.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut text = String::new();
        std::io::BufRead::read_line(&mut reader, &mut text).unwrap();
        assert!(matches!(
            serde_json::from_str(&text),
            Ok(Request::Compatibility)
        ));
        crate::send(&stream, &crate::Reply::Text("old 0.1.1".into())).unwrap();
        client.join().unwrap().unwrap();
    });
    assert_eq!(fs::read(&install.path).unwrap(), b"original");
    assert!(install.path.with_extension("next").is_file());
    assert!(!install.path.with_extension("previous").exists());
}

#[test]
fn incompatible_clients_and_unrelated_staged_files_are_never_activated() {
    let dir = tempfile::tempdir().unwrap();
    let install = Install::new(dir.path());
    let base = dir.path().join("absent");
    let next = install.path.with_extension("next");
    fs::write(&install.candidate, "#!/bin/sh\necho unsupported\n").unwrap();
    symlink("missing", &next).unwrap();
    assert!(install.apply(&base).is_err());
    assert!(next.is_symlink());
    fs::remove_file(&next).unwrap();
    install.apply(&base).unwrap();
    assert_eq!(
        fs::read(&next).unwrap(),
        fs::read(&install.candidate).unwrap()
    );
    assert_eq!(fs::read(&install.path).unwrap(), b"original");
}
