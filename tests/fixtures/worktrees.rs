use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-user-config"))
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

pub const FILE: &str = "src/file with spaces";
pub const ORIGINAL: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";

pub struct Repo {
    _temp: tempfile::TempDir,
    pub main: PathBuf,
    pub linked: PathBuf,
    pub base: String,
}

impl Repo {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("primary");
        let linked = temp.path().join("linked checkout");
        fs::create_dir_all(main.join("src")).unwrap();
        git(&main, &["init", "-b", "main"]);
        fs::write(main.join(FILE), ORIGINAL).unwrap();
        fs::write(main.join("old"), "old\n").unwrap();
        fs::write(main.join("data"), b"\0binary").unwrap();
        fs::write(main.join(".gitignore"), "private*\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-m", "base"]);
        let base = git(&main, &["rev-parse", "HEAD"]);
        git(
            &main,
            &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
        );
        Self {
            _temp: temp,
            main,
            linked,
            base,
        }
    }
}
