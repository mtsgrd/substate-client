//! Resolve comparison and GitHub evidence together. Dashboard names are
//! separate presentation hints, requested explicitly by the client.
//! All commands read local state. Never return a URL or Git's error output.
use super::{CheckoutState, invalid_git_output, optional_output, output, utf8};
use std::io;
use std::path::Path;
use substate_protocol::github::GitContext;
use substate_protocol::{is_object_id, validate_repository_name};

/// Actionable setup failures. No repository data is embedded in an issue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupIssue {
    RemoteChoice,
    RemoteHead,
    LocalMain,
    NoCommit,
    NoMergeBase,
}

impl std::fmt::Display for SetupIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RemoteChoice => {
                "select one remote with git config --local substate.remote <name>"
            }
            Self::RemoteHead => "remote default unknown, specify the comparison branch explicitly",
            Self::LocalMain => "no local main branch, specify the comparison branch explicitly",
            Self::NoCommit => "no commit at HEAD",
            Self::NoMergeBase => "no merge base with the comparison branch",
        })
    }
}

impl std::error::Error for SetupIssue {}

impl SetupIssue {
    fn error(self) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, self)
    }
}

/// Classify known setup errors without interpreting or exposing arbitrary I/O text.
pub fn setup_issue(error: &io::Error) -> Option<SetupIssue> {
    error.get_ref()?.downcast_ref().copied()
}

pub(crate) enum Comparison {
    Explicit(String),
    Remote,
    Automatic,
}

pub(crate) struct Selection {
    pub base: String,
    remote: Option<String>,
    /// The branch the base follows, by name, unless the base was given: the
    /// remote's default or local main.
    pub branch: Option<String>,
}

impl Comparison {
    pub(crate) fn check(&self, dir: &Path) -> io::Result<()> {
        // Explicit bases may arrive later. For automatic setup, give the
        // caller a useful error before it registers an unusable watch.
        if matches!(self, Self::Explicit(_)) {
            return self.resolve(dir).map(drop);
        }
        let head = commit_at(dir, "HEAD")?.ok_or_else(|| SetupIssue::NoCommit.error())?;
        let selected = self.resolve(dir)?;
        // symbolic-ref can succeed even after the target was pruned.
        if selected.remote.is_some() && commit_at(dir, &selected.base)?.is_none() {
            return Err(SetupIssue::RemoteHead.error());
        }
        selected.merge_base(dir, &head).map(drop)
    }

    pub(crate) fn resolve(&self, dir: &Path) -> io::Result<Selection> {
        let remote = selected_remote(dir)?;
        let (base, branch) = match (self, remote.as_deref()) {
            (Self::Explicit(name), _) => (name.clone(), None),
            (_, Some(name)) => {
                let prefix = format!("refs/remotes/{name}/");
                let head = format!("{prefix}HEAD");
                let target = optional_output(dir, &["symbolic-ref", "--quiet", &head])?;
                let Some(branch) = target
                    .as_deref()
                    .and_then(|t| t.strip_prefix(prefix.as_bytes()))
                else {
                    return Err(SetupIssue::RemoteHead.error());
                };
                let branch = str::from_utf8(branch).ok().map(|b| b.trim_end().to_owned());
                (head, branch)
            }
            (Self::Automatic, None) => {
                let main = "main";
                let base = format!("refs/heads/{main}");
                if optional_output(dir, &["show-ref", "--verify", "--quiet", &base])?.is_none() {
                    return Err(SetupIssue::LocalMain.error());
                }
                (base, Some(main.to_owned()))
            }
            (Self::Remote, None) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "no configured Git remote",
                ));
            }
        };
        Ok(Selection {
            base,
            remote,
            branch,
        })
    }
}

// Strip only the final delimiter. Duplicates retain an embedded NUL, which
// cannot match a remote name and fails both name and URL validation.
fn local_value(dir: &Path, key: &str) -> io::Result<Option<String>> {
    let Some(value) = optional_output(dir, &["config", "--local", "-z", "--get-all", key])? else {
        return Ok(None);
    };
    let value = utf8(&value)?
        .strip_suffix('\0')
        .ok_or_else(invalid_git_output)?;
    Ok(Some(value.to_owned()))
}

/// The comparison branch for role instructions, using the observer's remote selection.
pub fn default_branch(dir: &Path) -> Option<String> {
    Comparison::Automatic.resolve(dir).ok()?.branch
}

/// Where `commit` left the default branch: itself, if it is on it.
pub(crate) fn default_base(dir: &Path, commit: &str) -> Option<String> {
    let tip = Comparison::Automatic.resolve(dir).ok()?.base;
    let base = optional_output(dir, &["merge-base", commit, "--", &tip]).ok()??;
    Some(utf8(&base).ok()?.trim_end().to_owned())
}

fn selected_remote(dir: &Path) -> io::Result<Option<String>> {
    let names = output(dir, &["remote"])?;
    let mut names = utf8(&names)?.lines();
    if let Some(name) = local_value(dir, "substate.remote")? {
        if names.any(|candidate| candidate == name) {
            return Ok(Some(name));
        }
    } else if let (first, None) = (names.next(), names.next()) {
        return Ok(first.map(str::to_owned));
    }
    Err(SetupIssue::RemoteChoice.error())
}

impl Selection {
    pub(super) fn merge_base(&self, dir: &Path, head: &str) -> io::Result<(String, String)> {
        // Pin both history walks to the same comparison tip across fetches.
        let tip = commit_at(dir, &self.base)?.ok_or_else(|| super::git_error("merge-base"))?;
        let base = optional_output(dir, &["merge-base", head, "--", &tip])?
            .ok_or_else(|| SetupIssue::NoMergeBase.error())?;
        Ok((utf8(&base)?.trim_end().to_owned(), tip))
    }

    /// Whether the checked-out branch is on the remote as it stands: pushed,
    /// with nothing committed since. None without a remote. A push without
    /// `-u` sets no upstream, so the remote's branch of the same name counts
    /// too.
    pub(super) fn pushed(&self, dir: &Path, state: &CheckoutState) -> io::Result<Option<bool>> {
        let Some(remote) = &self.remote else {
            return Ok(None);
        };
        let reference = utf8(&state.reference)?;
        let Some(branch) = reference.strip_prefix("refs/heads/") else {
            return Ok(Some(false));
        };
        let here = |head: Option<String>| head.as_deref() == Some(state.head.as_str());
        Ok(Some(
            here(tracking_head(dir, remote, reference)?)
                || here(commit_at(dir, &format!("refs/remotes/{remote}/{branch}"))?),
        ))
    }

    pub(super) fn context(
        &self,
        dir: &Path,
        state: &CheckoutState,
    ) -> io::Result<Option<GitContext>> {
        let Some(remote) = &self.remote else {
            return Ok(None);
        };
        let url = output(dir, &["remote", "get-url", "--", remote])?;
        let Some(slug) = str::from_utf8(&url)
            .ok()
            .and_then(|s| github_slug(s.strip_suffix('\n')?))
        else {
            return Ok(None);
        };

        if !is_object_id(&state.head) {
            return Ok(None);
        }
        let reference = utf8(&state.reference)?;
        let branch = reference.strip_prefix("refs/heads/").map(str::to_owned);
        let upstream_head = if branch.is_some() {
            tracking_head(dir, remote, reference)?
        } else {
            None
        };
        Ok(Some(GitContext {
            slug,
            branch,
            head: state.head.clone(),
            upstream_head,
        }))
    }
}

fn tracking_head(dir: &Path, remote: &str, reference: &str) -> io::Result<Option<String>> {
    // Let Git map the branch through its fetch refspec. A same-named ref
    // on a fork or a local tracking branch is not evidence for this remote.
    let upstream = output(
        dir,
        &[
            "for-each-ref",
            "--format=%(upstream:remotename)%00%(upstream)",
            reference,
        ],
    )?;
    let Some((name, tracking)) = utf8(&upstream)?.trim_end().split_once('\0') else {
        return Ok(None);
    };
    if name != remote || !tracking.starts_with(&format!("refs/remotes/{remote}/")) {
        return Ok(None);
    }
    Ok(commit_at(dir, tracking)?.filter(|oid| is_object_id(oid)))
}

pub(super) fn commit_at(dir: &Path, reference: &str) -> io::Result<Option<String>> {
    let oid = optional_output(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )?;
    oid.map(|bytes| Ok(utf8(&bytes)?.trim_end().to_owned()))
        .transpose()
}

/// The branch checked out at `dir`, or None where HEAD is on no branch.
pub fn branch(dir: &Path) -> io::Result<Option<String>> {
    let head = optional_output(dir, &["symbolic-ref", "--quiet", "HEAD"])?;
    let named = |reference: Vec<u8>| {
        let name = utf8(&reference)?.trim_end().strip_prefix("refs/heads/");
        Ok(name.map(str::to_owned))
    };
    head.map_or(Ok(None), named)
}

/// Suggest an owner/repository label for this worktree's personal dashboard.
/// Read only repository-local configuration, before any URL rewrites. A
/// configured but unsafe tracking remote must not identify a different fork.
pub fn repository_name(root: &Path) -> Option<String> {
    let remote = match branch(root).ok()? {
        Some(branch) => local_value(root, &format!("branch.{branch}.remote")).ok()?,
        None => None,
    };
    let name = remote.as_deref().unwrap_or("origin");
    if matches!(name, "" | ".") || name.contains(':') || name.contains(char::is_control) {
        return None;
    }
    let url = local_value(root, &format!("remote.{name}.url")).ok()??;
    dashboard_label(&url)
}

fn remote_parts(url: &str) -> Option<(&str, &str, &str)> {
    if url.contains(['?', '#', '\\']) || url.contains(char::is_control) {
        return None;
    }
    let (scheme, authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            (scheme, authority, path)
        }
        None => {
            let (authority, path) = url.split_once(':')?;
            // SCP syntax requires a host before the first slash. Reject
            // drive-relative paths and incomplete URL schemes too.
            if authority.contains('/')
                || authority.len() <= 1
                || matches!(
                    authority.to_ascii_lowercase().as_str(),
                    "file" | "https" | "http" | "ssh"
                )
            {
                return None;
            }
            ("ssh", authority, path)
        }
    };
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = match path.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("git") => stem,
        _ => path,
    };
    Some((scheme, authority, path))
}

fn dashboard_label(url: &str) -> Option<String> {
    let (scheme, authority, path) = remote_parts(url)?;
    let host = match scheme.to_ascii_lowercase().as_str() {
        "ssh" => authority.strip_prefix("git@").unwrap_or(authority),
        "https" => authority,
        _ => return None,
    };
    let host = if let Some((host, port)) = host.split_once(':') {
        if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok()? == 0 {
            return None;
        }
        host
    } else {
        host
    };
    if !host.bytes().any(|b| b.is_ascii_alphanumeric())
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        || !path.contains('/')
    {
        return None;
    }
    validate_repository_name(path).ok()?;
    Some(path.to_owned())
}

fn github_slug(url: &str) -> Option<String> {
    let (scheme, authority, path) = remote_parts(url)?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    match (
        scheme.to_ascii_lowercase().as_str(),
        host.to_ascii_lowercase().as_str(),
    ) {
        ("https", "github.com" | "github.com:443")
        | ("ssh", "github.com" | "github.com:22" | "ssh.github.com:443") => {}
        _ => return None,
    }
    let slug = path.to_ascii_lowercase();
    GitContext::valid_slug(&slug).then_some(slug)
}

#[cfg(test)]
mod tests {
    use super::{dashboard_label, github_slug};

    #[test]
    fn dashboard_names_keep_case_and_drop_transport_and_git_suffix() {
        for url in [
            "git@code.example:My.Team/Project_2-rc.git",
            "build-host:My.Team/Project_2-rc",
            "ssh://git@code.example:2222/My.Team/Project_2-rc.git/",
            "ssh://code.example/My.Team/Project_2-rc",
            "https://code.example:8443/My.Team/Project_2-rc/",
            "HTTPS://code.example/My.Team/Project_2-rc.GIT",
        ] {
            assert_eq!(
                dashboard_label(url).as_deref(),
                Some("My.Team/Project_2-rc")
            );
        }
    }

    #[test]
    fn labels_reject_local_paths_credentials_and_untrusted_url_parts() {
        for url in [
            "/tmp/owner/repo.git",
            "owner/repo.git",
            "../checkout:owner/repo",
            "C:owner/repo",
            "C:\\owner\\repo",
            "file:owner/repo",
            "file:///owner/repo",
            "git://code.example/owner/repo",
            "http://code.example/owner/repo",
            "https:///owner/repo",
            "https://code.example:not-a-port/owner/repo",
            "https://code.example:65536/owner/repo",
            "https://user:placeholder@code.example/owner/repo",
            "https://placeholder@code.example/owner/repo",
            "ssh://git:placeholder@code.example/owner/repo",
            "git@other@code.example:owner/repo",
            "ssh://code.example/owner/repo?token=placeholder",
            "git@code.example:owner/repo.git#fragment",
            "https://code.example/owner/repo.git\n",
            "https://code.example/owner/repo\r/other",
        ] {
            assert!(dashboard_label(url).is_none());
        }
    }

    #[test]
    fn inferred_names_require_exactly_two_valid_components() {
        for path in [
            "alias",
            "a/b/c",
            "a//b",
            "/a/b",
            "a/",
            "a/.git",
            "../b",
            "a/..",
            "a/b.git//",
            "a/b%2Fc",
            "a/b@c",
            "a/b c",
            "a/b\\c",
            "a/b\u{202e}",
            "a/β",
        ] {
            assert!(dashboard_label(&format!("git@host:{path}")).is_none());
        }
    }

    #[test]
    fn inferred_names_have_a_longest_length() {
        let url = format!("https://host/a/{}", "b".repeat(158));
        assert!(dashboard_label(&url).is_some());
        assert!(dashboard_label(&format!("{url}b")).is_none());
    }

    #[test]
    fn github_transports_share_one_slug_without_user_info() {
        for url in [
            "https://GitHub.com/Example/Repo.Name.git",
            "https://user:placeholder@github.com:443/example/repo.name/",
            "git@github.com:EXAMPLE/Repo.Name.git",
            "ssh://git@github.com/Example/repo.name.git/",
            "ssh://git@github.com:22/Example/repo.name",
            "ssh://git@ssh.github.com:443/example/Repo.Name",
        ] {
            assert_eq!(github_slug(url).as_deref(), Some("example/repo.name"));
        }
    }

    #[test]
    fn malformed_or_unrelated_urls_do_not_become_github_evidence() {
        for url in [
            "/tmp/team/repo.git",
            "git@example.invalid:owner/repo.git",
            "https://github.com.invalid/owner/repo",
            "https://github.com@not-github.invalid/owner/repo",
            "file://github.com/owner/repo",
            "ssh://git@github.com:2222/owner/repo",
            "https://github.com/owner/repo/extra",
            "https://github.com/owner/repo?extra",
            "https://github.com/owner/repo#fragment",
            "https://github.com/owner/%2Fsecret",
            "git@github.com:owner/.git",
            "git@github.com:../repo",
            "git@github.com:owner/repo\nother",
        ] {
            assert!(github_slug(url).is_none());
        }
    }
}
