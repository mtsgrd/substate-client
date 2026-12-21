//! Whether the default branch has moved past this checkout. Its head comes
//! from `substate/heads/BRANCH`, which follows the remote as GitHub reports
//! it, so a session hears of a move before it fetches. Said when a session
//! starts and when a watch ends: the two moments an agent looks.
use std::path::Path;
use std::process::{Command, Stdio};

/// What to tell session `name` if the default branch has commits its
/// checkout lacks, naming the files both sides changed.
pub(crate) fn moved(name: &str) -> Option<String> {
    let (root, _) = crate::git_setup::discover(&std::env::current_dir().ok()?).ok()?;
    let branch = substate_observation::default_branch(&root)?;
    let key = substate_coordination::github::head_key(&branch);
    let record = crate::watch::Reader::open(name).ok()?.status(&key).ok()??;
    let head = record.commit?;
    warning(&root, &branch, &head)
}

fn warning(root: &Path, branch: &str, head: &str) -> Option<String> {
    let short = &head[..head.len().min(7)];
    if !git(root, &["cat-file", "-e", &format!("{head}^{{commit}}")]).0 {
        return Some(format!(
            "{branch} has moved to {short}, which this checkout hasn't fetched. \
             Fetch and rebase before editing further."
        ));
    }
    if git(root, &["merge-base", "--is-ancestor", head, "HEAD"]).0 {
        return None;
    }
    let count = git(root, &["rev-list", "--count", &format!("HEAD..{head}")]).1;
    let base = git(root, &["merge-base", "HEAD", head]).1;
    let theirs = git(root, &["diff", "--name-only", &base, head]).1;
    let theirs = lines(&theirs);
    // The working tree too: edits not yet committed are the ones at risk.
    let ours = git(root, &["diff", "--name-only", &base]).1;
    let ours = lines(&ours);
    let both: Vec<&str> = theirs
        .iter()
        .copied()
        .filter(|f| ours.contains(f))
        .collect();
    let commits = if count == "1" { "commit" } else { "commits" };
    let mut text = format!(
        "{branch} has {count} {commits} this checkout lacks, up to {short}. \
         Rebase before editing further."
    );
    if !both.is_empty() {
        text.push_str(&format!(
            " They change files you changed: {}.",
            both.join(", ")
        ));
    }
    Some(text)
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().filter(|line| !line.is_empty()).collect()
}

/// Whether git succeeded, and what it printed, trimmed.
fn git(root: &Path, args: &[&str]) -> (bool, String) {
    let Ok(output) = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["--no-optional-locks", "-c", "core.quotePath=false"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return (false, String::new());
    };
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@example.test"],
            &["config", "user.name", "t"],
        ] {
            assert!(git(dir.path(), args).0);
        }
        dir
    }

    fn commit(dir: &Path, file: &str, text: &str) -> String {
        std::fs::write(dir.join(file), text).unwrap();
        assert!(git(dir, &["add", file]).0);
        assert!(git(dir, &["commit", "-qm", file]).0);
        git(dir, &["rev-parse", "HEAD"]).1
    }

    #[test]
    fn a_moved_branch_is_named_with_the_files_both_sides_changed() {
        let dir = repo();
        let root = dir.path();
        commit(root, "a.rs", "1");
        assert!(git(root, &["switch", "-qc", "topic"]).0);
        assert!(git(root, &["switch", "-q", "main"]).0);
        commit(root, "a.rs", "2");
        let head = commit(root, "b.rs", "2");
        assert!(git(root, &["switch", "-q", "topic"]).0);
        std::fs::write(root.join("a.rs"), "mine").unwrap();
        let said = warning(root, "main", &head).unwrap();
        assert!(
            said.starts_with("main has 2 commits this checkout lacks"),
            "{said}"
        );
        assert!(
            said.ends_with("They change files you changed: a.rs."),
            "{said}"
        );
        assert!(git(root, &["checkout", "--", "a.rs"]).0);
        assert!(git(root, &["rebase", "-q", "main"]).0);
        assert_eq!(warning(root, "main", &head), None);
        let unknown = "f".repeat(40);
        assert!(
            warning(root, "main", &unknown)
                .unwrap()
                .contains("hasn't fetched")
        );
    }
}
