//! Exercise the real updater without contacting a release service.
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Install {
    root: tempfile::TempDir,
    cli: PathBuf,
    // Test builds accept SUBSTATE_RELEASE_KEY in place of the release key.
    key: Ed25519KeyPair,
}

// Copy in a process of its own. Linux won't run a file that is open for
// writing, and a child another test starts meanwhile inherits what this
// process has open, until it execs.
fn copy(from: &Path, to: &Path) {
    let status = Command::new("cp").args([from, to]).status().unwrap();
    assert!(status.success());
}

fn executable(path: &Path, script: &str) {
    let written = path.with_extension("written");
    fs::write(&written, script).unwrap();
    fs::set_permissions(&written, fs::Permissions::from_mode(0o755)).unwrap();
    copy(&written, path);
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
        copy(Path::new(&binary), &cli);
        executable(
            &dir.join("curl"),
            r#"#!/bin/sh
set -eu
while [ "$1" != --output ]; do shift; done
case "$3" in
  */latest/download/VERSION) cp "$HOME/version" "$2" ;;
  */download/v*/SHA256SUMS) cp "$HOME/sums" "$2" ;;
  */download/v*/SHA256SUMS.sig) cp "$HOME/sums.sig" "$2" ;;
  */download/v*/*.tar.gz) cp "$HOME/release" "$2" ;;
  *) exit 2 ;;
esac
"#,
        );
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        Self { root, cli, key }
    }

    // Publish checksums as the release would, signed by the test key.
    fn publish(&self, sums: &[u8]) {
        let root = self.root.path();
        fs::write(root.join("sums"), sums).unwrap();
        fs::write(root.join("sums.sig"), self.key.sign(sums)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let path = self.root.path();
        let mut cmd = Command::new(&self.cli);
        let spki = [
            &[
                0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
            ][..],
            self.key.public_key().as_ref(),
        ]
        .concat();
        cmd.env_clear()
            .env("SUBSTATE_RELEASE_KEY", STANDARD.encode(spki))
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
    let platform = if cfg!(target_os = "macos") {
        "darwin-arm64"
    } else {
        "linux-x86_64"
    };
    let sums = format!(
        "{}  substate-client-999.0.0-{platform}.tar.gz\n",
        "0".repeat(64)
    );
    install.publish(sums.as_bytes());
    fs::write(root.join("release"), "damaged").unwrap();
    let result = install.update("999.0.0");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("checksum mismatch"));
    // Checksums that the release key did not sign are never used.
    fs::write(root.join("sums"), sums.replace('0', "1")).unwrap();
    let result = install.update("999.0.0");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("signature mismatch"));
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

// Its checksums are signed, but the executable has no Apple code signature.
// The macOS installer must reject it. Linux exercises the full signature,
// checksum, switch and rollback path offline.
fn uncodesigned_release(install: &Install) {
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
    install.publish(&out.stdout);
    fs::rename(root.join(archive), root.join("release")).unwrap();
}

#[test]
fn the_platform_verifier_controls_activation() {
    let install = Install::new();
    let original = install.version();
    uncodesigned_release(&install);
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
