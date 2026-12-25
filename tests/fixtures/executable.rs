//! Put executables in place for a test to run.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

// Copy in a process of its own. Linux won't run a file that is open for
// writing, and a child another test starts meanwhile inherits what this
// process has open, until it execs.
pub fn copy(from: &Path, to: &Path) {
    let status = Command::new("cp").args([from, to]).status().unwrap();
    assert!(status.success());
}

pub fn script(path: &Path, text: &str) {
    let written = path.with_extension("written");
    fs::write(&written, text).unwrap();
    fs::set_permissions(&written, fs::Permissions::from_mode(0o755)).unwrap();
    copy(&written, path);
}
