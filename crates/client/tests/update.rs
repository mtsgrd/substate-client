//! Exercise the real updater without contacting a release service.
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Install {
    root: tempfile::TempDir,
    cli: PathBuf,
}

fn executable(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Install {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(".local/bin");
        fs::create_dir_all(&dir).unwrap();
        let cli = dir.join("substate");
        let binary = std::env::var_os("SUBSTATE_CLI")
            .or_else(|| std::env::var_os("CARGO_BIN_EXE_substate"))
            .or_else(|| option_env!("CARGO_BIN_EXE_substate").map(Into::into))
            .unwrap();
        fs::copy(binary, &cli).unwrap();
        executable(
            &dir.join("curl"),
            r#"#!/bin/sh
set -eu
while [ "$1" != --output ]; do shift; done
case "$3" in
  */latest/download/VERSION) cp "$HOME/version" "$2" ;;
  */download/v*/*.tar.gz.sha256) cp "$HOME/checksum" "$2" ;;
  */download/v*/*.tar.gz) cp "$HOME/release" "$2" ;;
  *) exit 2 ;;
esac
"#,
        );
        Self { root, cli }
    }

    fn command(&self, args: &[&str]) -> Command {
        let path = self.root.path();
        let mut cmd = Command::new(&self.cli);
        cmd.env_clear()
            .env("HOME", path)
            .env("SUBSTATE_HOME", path.join("fixture"))
            .env("SUBSTATE_FIXTURE", "login")
            .env(
                "PATH",
                format!("{}/.local/bin:/usr/bin:/bin", path.display()),
            )
            .current_dir(path)
            .args(args);
        cmd
    }

    fn version(&self) -> String {
        let out = self.command(&["--version"]).output().unwrap();
        let version = String::from_utf8(out.stdout).unwrap();
        version.trim().strip_prefix("substate ").unwrap().into()
    }

    fn update(&self, version: &str) -> Output {
        fs::write(self.root.path().join("version"), version).unwrap();
        self.command(&["update"]).output().unwrap()
    }
}

#[test]
fn same_version_and_older_releases_do_not_download_or_start_a_daemon() {
    let install = Install::new();
    let version = install.version();
    let result = install.update(&version);
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("Already up to date"));
    assert!(install.update("0.0.0").status.success());
    assert_eq!(install.version(), version);
    assert!(!install.root.path().join("fixture/daemon.sock").exists());
    assert!(!install.cli.with_extension("previous").exists());
}

#[test]
fn failed_verification_never_replaces_the_installation() {
    let install = Install::new();
    let version = install.version();
    let root = install.root.path();
    fs::write(root.join("checksum"), "incorrect").unwrap();
    fs::write(root.join("release"), "damaged").unwrap();
    let result = install.update("999.0.0");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("checksum mismatch"));
    assert!(!install.update("999.0.0\n.invalid").status.success());
    assert_eq!(install.version(), version);
    assert!(!install.cli.with_extension("previous").exists());
    assert!(!install.cli.with_extension("next").exists());
}

#[test]
fn a_package_manager_symlink_is_left_to_its_owner() {
    let install = Install::new();
    let managed = install.root.path().join("managed");
    fs::rename(&install.cli, &managed).unwrap();
    symlink(&managed, &install.cli).unwrap();
    let result = install.update("999.0.0");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("package manager"));
    assert!(install.cli.is_symlink());
}

// This is intentionally unsigned. The macOS installer must reject it.
// Linux exercises the full checksum, switch and rollback path offline.
fn unsigned_release(install: &Install) {
    let root = install.root.path();
    let bin = root.join("substate/bin");
    fs::create_dir_all(&bin).unwrap();
    let response = install.command(&["--update-protocol"]).output().unwrap();
    let protocol = String::from_utf8(response.stdout).unwrap();
    executable(
        &bin.join("substate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n--version) echo 'substate 999.0.0' ;;\n--update-protocol) echo '{}' ;;\n*) exit 1 ;;\nesac\n",
            protocol.trim()
        ),
    );
    let platform = if cfg!(target_os = "macos") {
        "darwin-arm64"
    } else {
        "linux-x86_64"
    };
    let archive = format!("substate-client-999.0.0-{platform}.tar.gz");
    assert!(
        Command::new("tar")
            .current_dir(root)
            .args(["-czf", &archive, "substate/bin/substate"])
            .status()
            .unwrap()
            .success()
    );
    let mut checksum = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("shasum");
        cmd.args(["-a", "256"]);
        cmd
    } else {
        Command::new("sha256sum")
    };
    let out = checksum.current_dir(root).arg(&archive).output().unwrap();
    assert!(out.status.success());
    fs::write(root.join("checksum"), out.stdout).unwrap();
    fs::rename(root.join(archive), root.join("release")).unwrap();
}

#[test]
fn the_platform_verifier_controls_activation() {
    let install = Install::new();
    let original = install.version();
    unsigned_release(&install);
    let response = install.update("999.0.0");
    let backup = install.cli.with_extension("previous");
    if cfg!(target_os = "macos") {
        assert!(!response.status.success());
        assert!(!backup.exists());
    } else {
        assert!(response.status.success());
        assert_eq!(install.version(), "999.0.0");
        assert!(String::from_utf8_lossy(&response.stdout).contains(backup.to_str().unwrap()));
        fs::rename(backup, &install.cli).unwrap();
    }
    assert_eq!(install.version(), original);
    assert!(!install.cli.with_extension("next").exists());
}
