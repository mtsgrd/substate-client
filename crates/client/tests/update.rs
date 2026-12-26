//! Exercise the real updater without contacting a release service.
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Install {
    root: tempfile::TempDir,
    cli: PathBuf,
    // Test builds accept SUBSTATE_RELEASE_KEY in place of the release key.
    key: Ed25519KeyPair,
}

#[path = "../../../tests/fixtures/executable.rs"]
mod executable;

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
        executable::copy(Path::new(&binary), &cli);
        executable::script(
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

    /// What it left beside the client, of the update or the one before.
    fn left(&self, extension: &str) -> bool {
        self.cli.with_extension(extension).exists()
    }

    /// Fails unless this update is refused, says why and changes nothing.
    #[track_caller]
    fn refuses(&self, version: &str, why: &str) {
        let before = self.version();
        let result = self.update(version);
        let said = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(said.contains(why), "{said}");
        assert_eq!(self.version(), before);
        assert!(!self.left("previous") && !self.left("next"));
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
    for release in [&version, "0.0.0"] {
        let result = install.update(release);
        let said = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && said.contains("Already up to date"));
        assert_eq!(install.version(), version);
        assert!(!install.root.path().join("fixture/daemon.sock").exists());
        assert!(!install.left("previous"));
    }
}

const PLATFORM: &str = if cfg!(target_os = "macos") {
    "darwin-arm64"
} else {
    "linux-x86_64"
};

/// One whose next release is signed, but isn't what the checksums say.
fn damaged() -> Install {
    let install = Install::new();
    let zeros = "0".repeat(64);
    let sums = format!("{zeros}  substate-client-999.0.0-{PLATFORM}.tar.gz\n");
    install.publish(sums.as_bytes());
    fs::write(install.root.path().join("release"), "damaged").unwrap();
    install
}

#[test]
fn a_damaged_release_never_replaces_the_installation() {
    damaged().refuses("999.0.0", "checksum mismatch");
}

#[test]
fn checksums_the_release_key_did_not_sign_are_never_used() {
    let install = damaged();
    fs::write(install.root.path().join("sums"), "1".repeat(64)).unwrap();
    install.refuses("999.0.0", "signature mismatch");
}

#[test]
fn a_version_that_is_none_is_refused() {
    damaged().refuses("999.0.0\n.invalid", "");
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

/// One whose next release is whole and its checksums signed, but the
/// executable has no Apple code signature.
fn uncodesigned() -> Install {
    let install = Install::new();
    let root = install.root.path();
    let bin = root.join("substate/bin");
    fs::create_dir_all(&bin).unwrap();
    let response = install.command(&["--update-protocol"]).output().unwrap();
    let protocol = String::from_utf8(response.stdout).unwrap();
    executable::script(
        &bin.join("substate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n--version) echo 'substate 999.0.0' ;;\n--update-protocol) echo '{}' ;;\n--after-update) touch \"$HOME/settled\" ;;\n*) exit 1 ;;\nesac\n",
            protocol.trim()
        ),
    );
    let archive = format!("substate-client-999.0.0-{PLATFORM}.tar.gz");
    let run = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        let out = command.current_dir(root).args(args).output().unwrap();
        assert!(out.status.success(), "{program} failed");
        out.stdout
    };
    run("tar", &["-czf", &archive, "substate/bin/substate"]);
    install.publish(&if cfg!(target_os = "macos") {
        run("shasum", &["-a", "256", &archive])
    } else {
        run("sha256sum", &[&archive])
    });
    fs::rename(root.join(archive), root.join("release")).unwrap();
    install
}

#[test]
#[cfg(target_os = "macos")]
fn an_update_without_apples_signature_is_refused() {
    uncodesigned().refuses("999.0.0", "");
}

// The full signature, checksum, switch and rollback path, offline.
#[test]
#[cfg(not(target_os = "macos"))]
fn an_update_replaces_the_client_and_says_where_the_former_is() {
    let install = uncodesigned();
    let former = fs::read(&install.cli).unwrap();
    let response = install.update("999.0.0");
    let said = String::from_utf8_lossy(&response.stdout);
    let backup = install.cli.with_extension("previous");
    assert_eq!(install.version(), "999.0.0", "{response:?}");
    assert!(said.contains(backup.to_str().unwrap()), "{said}");
    assert!(fs::read(backup).unwrap() == former && !install.left("next"));
}

/// What the client runs itself with when a release may be out.
const AUTO: &str = "--auto-update";

#[test]
fn a_client_told_not_to_update_itself_leaves_a_release_alone() {
    let install = uncodesigned();
    let version = install.version();
    let chosen = install.command(&["update", "--auto", "off"]).output();
    let alone = install.command(&[AUTO, "999.0.0"]).output().unwrap();
    assert!(chosen.unwrap().status.success() && alone.status.success());
    assert_eq!(install.version(), version);
    assert!(!install.root.path().join("settled").exists());
}

#[test]
fn a_release_we_did_not_sign_is_never_taken_unasked() {
    let install = damaged();
    let version = install.version();
    fs::write(install.root.path().join("sums"), "1".repeat(64)).unwrap();
    let refused = install.command(&[AUTO, "999.0.0"]).output().unwrap();
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && said.contains("signature mismatch"),
        "{said}"
    );
    assert_eq!(install.version(), version);
}

// The announced release is installed even where the latest isn't it yet, and
// the new client finishes the work.
#[test]
#[cfg(not(target_os = "macos"))]
fn an_announced_release_is_installed_and_settles_in() {
    let install = uncodesigned();
    fs::write(install.root.path().join("version"), "0.0.0").unwrap();
    let response = install.command(&[AUTO, "999.0.0"]).output().unwrap();
    assert_eq!(install.version(), "999.0.0", "{response:?}");
    assert!(install.root.path().join("settled").exists());
    assert!(install.left("previous") && !install.left("next"));
}

/// A daemon of an old release in `home`, which says its version and stops
/// when asked to. How many asked it anything.
fn older(home: &Path) -> impl FnOnce() -> usize + use<> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::{fs::DirBuilderExt, net::UnixListener};
    let mut private = fs::DirBuilder::new();
    private.recursive(true).mode(0o700).create(home).unwrap();
    let socket = home.join("daemon.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (stop, stopped) = std::sync::mpsc::channel::<()>();
    let daemon = std::thread::spawn(move || {
        let mut asked = 0;
        while stopped.try_recv().is_err() {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            asked += usize::from(!request.is_empty());
            if request.to_lowercase().contains("stop") {
                fs::remove_file(&socket).unwrap();
                stream.write_all(b"\"Done\"\n").unwrap();
                break;
            }
            let version = b"{\"Text\":\"substate-runtime-1 0.0.1\"}\n";
            stream.write_all(version).unwrap();
        }
        asked
    });
    move || {
        let _ = stop.send(());
        daemon.join().unwrap()
    }
}

/// What was there after the new client settled in, and is stopped again.
struct Settled {
    install: Install,
    /// How often it asked the older daemon and the local-only one anything.
    asked: [usize; 2],
    /// What `daemon status` said then.
    status: String,
}

fn settled() -> Settled {
    let install = Install::new();
    let home = install.root.path().join("fixture");
    fs::create_dir(install.root.path().join(".claude")).unwrap();
    let paired = older(&home);
    let local = older(&home.join("l-123456789abc"));
    let says = |words: &[&str]| {
        let done = install.command(words).output().unwrap();
        assert!(done.status.success(), "{done:?}");
        String::from_utf8(done.stdout).unwrap()
    };
    says(&["--after-update"]);
    let asked = [paired(), local()];
    let status = says(&["daemon", "status"]);
    says(&["daemon", "stop"]);
    Settled {
        install,
        asked,
        status,
    }
}

#[test]
fn a_new_client_replaces_older_daemons_but_not_local_ones() {
    let settled = settled();
    let runs = settled.status.starts_with("running");
    // The older one was asked its version, then to stop.
    assert_eq!((settled.asked, runs), ([2, 0], true));
}

#[test]
fn an_update_installs_no_guide_where_there_is_none() {
    let settled = settled();
    let skills = settled.install.root.path().join(".claude/skills");
    assert!(!skills.exists());
}
