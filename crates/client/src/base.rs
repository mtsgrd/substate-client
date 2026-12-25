//! Whether the default branch has moved past this checkout. Its head comes
//! from `substate/heads/BRANCH`, which follows the remote as GitHub reports
//! it, so a session hears of a move before it fetches. Said when a session
//! starts and when a watch ends: the two moments an agent looks.
use std::path::Path;

/// What to tell session `name` if the default branch has commits its
/// checkout lacks, naming the files both sides changed. Nothing once all its
/// work has landed: there is none left to rebase.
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
    // Work that has landed is no longer the session's to rebase, though its
    // commits here have other IDs than the ones that landed.
    let own = git(root, &["rev-parse", "HEAD"]).1;
    let landed = substate_observation::landed(root, &base, &own, head);
    // The working tree too: edits not yet committed are the ones at risk.
    let since = landed.as_deref().unwrap_or(&base);
    let ours = git(root, &["diff", "--name-only", since]);
    if landed.is_some() && ours.0 && ours.1.is_empty() {
        return None;
    }
    let ours = lines(&ours.1);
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
    let Ok(output) = substate_observation::git(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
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

    /// Runs each command in turn, words parted by spaces.
    fn run(root: &Path, commands: &[&str]) {
        for command in commands {
            let words: Vec<_> = command.split(' ').collect();
            assert!(git(root, &words).0, "{command}");
        }
    }

    /// A checkout of `topic`, which lacks main's later commits to a.rs and
    /// b.rs, with main's head.
    fn behind() -> (tempfile::TempDir, String) {
        let dir = repo();
        let root = dir.path();
        commit(root, "a.rs", "1");
        run(root, &["branch topic"]);
        commit(root, "a.rs", "2");
        let head = commit(root, "b.rs", "2");
        run(root, &["switch -q topic"]);
        (dir, head)
    }

    #[test]
    fn a_moved_branch_is_named_with_the_files_both_sides_changed() {
        let (dir, head) = behind();
        std::fs::write(dir.path().join("a.rs"), "mine").unwrap();
        let said = warning(dir.path(), "main", &head).unwrap();
        let expected = format!(
            "main has 2 commits this checkout lacks, up to {}. Rebase before editing further. \
             They change files you changed: a.rs.",
            &head[..7]
        );
        assert_eq!(said, expected);
    }

    #[test]
    fn a_rebased_checkout_lacks_nothing() {
        let (dir, head) = behind();
        run(dir.path(), &["rebase -q main"]);
        assert_eq!(warning(dir.path(), "main", &head), None);
    }

    #[test]
    fn a_head_not_fetched_yet_is_said_to_be() {
        let said = warning(repo().path(), "main", &substate_testkit::sha('f')).unwrap();
        assert!(said.contains("hasn't fetched"), "{said}");
    }

    /// A checkout of `topic`, whose one commit to a.rs landed on main under
    /// another ID between two others, with main's head before and after.
    fn landed() -> (tempfile::TempDir, String, String) {
        let dir = repo();
        let root = dir.path();
        commit(root, "a.rs", "1");
        run(root, &["switch -qc topic"]);
        let own = commit(root, "a.rs", "2");
        run(root, &["switch -q main"]);
        let before = commit(root, "b.rs", "1");
        run(root, &[&format!("cherry-pick {own}")]);
        let after = commit(root, "c.rs", "1");
        run(root, &["switch -q topic"]);
        (dir, before, after)
    }

    #[test]
    fn a_session_whose_work_all_landed_has_nothing_to_rebase() {
        let (dir, before, after) = landed();
        assert!(warning(dir.path(), "main", &before).is_some());
        assert_eq!(warning(dir.path(), "main", &after), None);
    }

    #[test]
    fn an_edit_begun_since_a_landing_is_named() {
        let (dir, _, head) = landed();
        std::fs::write(dir.path().join("a.rs"), "3").unwrap();
        let said = warning(dir.path(), "main", &head).unwrap();
        assert!(said.ends_with("you changed: a.rs."), "{said}");
    }

    #[test]
    fn a_commit_made_since_a_landing_is_named_alone() {
        let (dir, _, head) = landed();
        commit(dir.path(), "c.rs", "mine");
        let said = warning(dir.path(), "main", &head).unwrap();
        assert!(said.ends_with("you changed: c.rs."), "{said}");
    }
}
