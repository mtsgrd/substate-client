mod bases;
mod context;
mod origins;
mod places;
mod runs;
pub(crate) use context::Comparison;
pub(crate) use context::default_base;
pub use context::{SetupIssue, branch, default_branch, repository_name, setup_issue};
pub use places::{Place, anchor, follow, place};
pub use runs::{contains, run};

use crate::Fingerprints;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use substate_protocol::{Lines, WorkingSet};

pub(crate) struct Checkout {
    pub root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    // Keep the original directory alive. Git can reuse a removed
    // worktree's path, and the filesystem could reuse its inode too.
    #[cfg(unix)]
    git_dir_handle: std::fs::File,
    history: origins::History,
    landing: origins::Landing,
    bases: bases::Bases,
    /// The same, as of the comparison branch's head.
    tip_bases: bases::Bases,
    /// The last snapshot found conflicts still being resolved, as in a
    /// stopped rebase or merge. Its ranges say nothing yet.
    pub resolving: bool,
}

/// A commit, checkout or rebase crossed the scan, which has nothing to
/// report. The next one reads the checkout as Git left it.
#[derive(Debug)]
pub(crate) struct Moved;

impl std::fmt::Display for Moved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Git checkout changed during observation")
    }
}

impl std::error::Error for Moved {}

/// The last commit of `base..head` verified to have landed in `tip` under
/// other IDs, as a rebased landing does, with every commit before it.
pub fn landed(root: &Path, base: &str, head: &str, tip: &str) -> Option<String> {
    let mut landing = origins::Landing::default();
    landing.resolve(root, base, head, tip).end.clone()
}

#[derive(PartialEq, Eq)]
struct CheckoutState {
    head: String,
    // Local-only checkouts need not have UTF-8 branch names.
    reference: Vec<u8>,
    index: Option<(u64, u64)>,
}

#[cfg(unix)]
fn file_id(metadata: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

impl Checkout {
    #[cfg(unix)]
    pub fn local_repository(&self) -> io::Result<substate_protocol::RepositoryId> {
        // The local service must group linked worktrees, never independent
        // clones. No remote URLs, credentials or paths in the identifier.
        let common = self.common_dir.canonicalize()?;
        let (device, inode) = file_id(&common.metadata()?);
        let mut input = format!("substate-local-v1\0{device}\0{inode}\0").into_bytes();
        input.extend_from_slice(common.as_os_str().as_encoded_bytes());
        let digest = hash_object(&self.root, &input)?
            .ok_or_else(|| io::Error::other("cannot identify local repository"))?;
        Ok(substate_protocol::RepositoryId(format!("local-{digest}")))
    }

    pub fn discover(dir: &Path) -> io::Result<Self> {
        let paths = output(
            dir,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--absolute-git-dir",
                "--git-common-dir",
            ],
        )?;
        let mut paths = utf8(&paths)?.lines();
        let [Some(root), Some(git_dir), Some(common_dir), None] =
            std::array::from_fn(|_| paths.next())
        else {
            return Err(invalid_git_output());
        };
        Ok(Self {
            root: Path::new(root).canonicalize()?,
            git_dir: git_dir.into(),
            common_dir: common_dir.into(),
            #[cfg(unix)]
            git_dir_handle: std::fs::File::open(git_dir)?,
            history: origins::History::default(),
            landing: origins::Landing::default(),
            bases: bases::Bases::default(),
            tip_bases: bases::Bases::default(),
            resolving: false,
        })
    }

    fn same_checkout(&self, dir: &Path) -> io::Result<bool> {
        if dir != self.git_dir {
            return Ok(false);
        }
        #[cfg(unix)]
        if file_id(&self.git_dir_handle.metadata()?) != file_id(&dir.metadata()?) {
            return Ok(false);
        }
        Ok(true)
    }

    // Git replaces this worktree's index by atomic rename. A restore
    // can do so without changing either HEAD or the checked-out branch.
    fn index_id(&self) -> io::Result<Option<(u64, u64)>> {
        #[cfg(unix)]
        match self.git_dir.join("index").metadata() {
            Ok(metadata) => Ok(Some(file_id(&metadata))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
        #[cfg(not(unix))]
        Ok(None)
    }

    // Check where Git actually resolved this checkout. A linked worktree
    // can move away and leave a different one at the watched path.
    fn state(&self) -> io::Result<CheckoutState> {
        let refs = output(
            &self.root,
            &[
                "rev-parse",
                "--absolute-git-dir",
                "HEAD",
                "--symbolic-full-name",
                "HEAD",
                "--",
            ],
        )?;
        let mut fields = refs.split(|&b| b == b'\n');
        let [Some(dir), Some(id), Some(reference)] = std::array::from_fn(|_| fields.next()) else {
            return Err(invalid_git_output());
        };
        if !self.same_checkout(Path::new(utf8(dir)?))? {
            return Err(io::Error::other("watched Git checkout changed"));
        }
        Ok(CheckoutState {
            head: utf8(id)?.to_owned(),
            reference: reference.to_owned(),
            index: self.index_id()?,
        })
    }

    pub fn snapshot(
        &mut self,
        comparison: &Comparison,
        include_untracked: bool,
        mut fingerprints: Option<&mut Fingerprints>,
    ) -> io::Result<WorkingSet> {
        let state = self.state()?;
        let selected = comparison.resolve(&self.root)?;
        let git = selected.context(&self.root, &state)?;
        let (base, tip) = selected.merge_base(&self.root, &state.head)?;
        let landed = self.landing.resolve(&self.root, &base, &state.head, &tip);
        let published = landed.landed.clone();
        // A partial landing advances only its verified paths. Compare
        // both index and disk to detect even a return to the fork.
        let base = landed.end.as_deref().unwrap_or(&base);
        let mut insertions = BTreeMap::new();
        let (mut files, mut resolving) = Self::changes(
            &self.root,
            base,
            fingerprints.as_deref_mut().map(|fp| (base, fp)),
            &mut insertions,
            |path| {
                landed
                    .partial
                    .as_ref()
                    .is_none_or(|(_, paths)| !paths.contains(path))
            },
        )?;
        if let Some((end, paths)) = &landed.partial {
            let (more, unmerged) = Self::changes(
                &self.root,
                end,
                fingerprints.as_deref_mut().map(|fp| (base, fp)),
                &mut insertions,
                |path| paths.contains(path),
            )?;
            files.extend(more);
            resolving |= unmerged;
        }
        self.resolving = resolving;
        let evidence = self.history.clean(&self.root, base, &state.head, &files);
        // Uncommitted edits are not on the remote yet. Without a remote
        // nothing can be pushed, so edits are ordered as they come.
        let pushed = !files.is_empty()
            && selected
                .pushed(&self.root, &state)?
                .is_none_or(|pushed| pushed && evidence.dirty.is_empty());
        let mut bases = self.bases.of(&self.root, base, &files);
        let rebased = if tip == base {
            BTreeMap::new()
        } else {
            let newer = self.tip_bases.of(&self.root, &tip, &files);
            bases::rebased(&self.root, base, &tip, &files, &bases, &newer)
                .into_iter()
                .filter(|(path, _)| !landed.paths.contains_key(path))
                .collect()
        };
        for (path, lines) in &files {
            if lines.is_some()
                && let Some(id) = landed.paths.get(path)
            {
                bases.insert(path.clone(), id.clone());
            }
        }
        if let Some(fingerprints) = fingerprints {
            fingerprints.mark_dirty(&evidence.dirty);
            fingerprints.mark_head(&state.head);
        }
        if include_untracked {
            let paths = output(
                &self.root,
                &["ls-files", "-z", "--others", "--exclude-standard"],
            )?;
            for path in paths.split(|&b| b == 0).filter(|p| !p.is_empty()) {
                files.entry(utf8(path)?.to_owned()).or_default();
            }
        }

        let base = base.to_owned();
        // A checkout or rebase may have crossed the two diffs. Discard
        // the whole scan, including fingerprints, for the caller to retry.
        if self.state()? != state {
            return Err(io::Error::other(Moved));
        }
        let work = WorkingSet {
            repository_name: None,
            task_title: None,
            session_name: None,
            doing: None,
            tool: None,
            tool_session: None,
            git,
            cherry_picks: evidence.cherry_picks,
            commits: evidence.commits,
            checkout: None,
            origins: evidence.origins,
            bases,
            rebased,
            landed: published,
            pushed,
            branch: std::str::from_utf8(&state.reference)
                .ok()
                .and_then(|reference| reference.strip_prefix("refs/heads/"))
                .map(str::to_owned),
            default_branch: selected.branch.clone(),
            report: crate::new_report_id()?,
            base,
            insertions,
            files,
        };
        work.validate()
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;
        Ok(work)
    }

    fn changes(
        root: &Path,
        base: &str,
        fingerprints: Option<(&str, &mut Fingerprints)>,
        insertions: &mut BTreeMap<String, Vec<Lines>>,
        include: impl Fn(&str) -> bool,
    ) -> io::Result<(Files, bool)> {
        let worktree = Self::tracked(root, base, false, fingerprints, Some(insertions), &include)?;
        let staged = Self::tracked(root, base, true, None, None, &include)?;
        let mut files = worktree.files;
        for (path, staged) in staged.files {
            let current = files.entry(path).or_default();
            if let Some(staged) = staged {
                merge_lines(current.get_or_insert_default(), staged);
            }
        }
        // Git marks a conflict only in the index. Its markers are no edit yet.
        let unmerged =
            |path: &String| worktree.unmerged.contains(path) || staged.unmerged.contains(path);
        for (path, points) in worktree.points.into_iter().chain(staged.points) {
            if !unmerged(&path)
                && let Some(current) = files.get_mut(&path)
            {
                merge_lines(current.get_or_insert_default(), points);
            }
        }
        let resolving = !worktree.unmerged.is_empty() || !staged.unmerged.is_empty();
        Ok((files, resolving))
    }

    fn tracked(
        root: &Path,
        base: &str,
        cached: bool,
        fingerprints: Option<(&str, &mut Fingerprints)>,
        insertions: Option<&mut BTreeMap<String, Vec<Lines>>>,
        include: &dyn Fn(&str) -> bool,
    ) -> io::Result<Diff> {
        let mut cmd = git(root);
        // Even with --no-optional-locks Git can refresh its stat cache
        // on every diff of a staged edit restored to base on disk.
        cmd.args(["-c", "diff.autoRefreshIndex=false", "diff"]);
        if cached {
            cmd.arg("--cached");
        }
        let mut child = cmd
            .args(["--raw", "--numstat", "-z"])
            .args(HUNKS)
            .args(["--submodule=short", base, "--"])
            .stdout(Stdio::piped())
            .spawn()?;
        let diff = parse_diff(
            BufReader::new(child.stdout.take().unwrap()),
            fingerprints,
            insertions,
            include,
        );
        let status = child.wait()?;
        if !status.success() {
            return Err(git_error("diff"));
        }
        diff
    }
}

/// Git in `dir`, as Substate runs it everywhere: on the checkout at `dir`
/// whatever a hook's environment names, without fetching missing objects,
/// writing back index stat data (which would wake the observer again) or
/// logging Git's errors.
pub fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    hardened(cmd, dir)
}

/// The same with nothing inherited, to read what the repository holds
/// alone: no environment but `PATH`, no system or user configuration and
/// no replace objects. None without a `PATH`.
pub fn isolated_git(dir: &Path) -> Option<Command> {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--no-replace-objects");
    Some(hardened(cmd, dir))
}

fn hardened(mut cmd: Command, dir: &Path) -> Command {
    cmd.current_dir(dir)
        .arg("--no-optional-locks")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// The object ID `git hash-object --stdin` gives `input` in `dir`'s
/// repository, without writing the object: an opaque digest of local
/// facts. None when Git gives none.
pub fn hash_object(dir: &Path, input: &[u8]) -> io::Result<Option<String>> {
    let mut child = git(dir)
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let written = child.stdin.take().unwrap().write_all(input);
    let result = child.wait_with_output()?;
    written?;
    let digest = str::from_utf8(&result.stdout)
        .unwrap_or_default()
        .trim_end();
    let given = result.status.success() && substate_protocol::is_object_id(digest);
    Ok(given.then(|| digest.to_owned()))
}

fn output(dir: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    optional_output(dir, args)?.ok_or_else(|| git_error(args[0]))
}

fn git_error(command: &str) -> io::Error {
    io::Error::other(format!("git {command} failed"))
}

// For queries such as config --get-all and rev-parse --verify --quiet,
// status 1 means that the requested value is absent.
fn optional_output(dir: &Path, args: &[&str]) -> io::Result<Option<Vec<u8>>> {
    let result = git(dir).args(args).output()?;
    match result.status.code() {
        Some(0) => Ok(Some(result.stdout)),
        Some(1) => Ok(None),
        _ => Err(git_error(args[0])),
    }
}

fn invalid_git_output() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Git output")
}

fn utf8(bytes: &[u8]) -> io::Result<&str> {
    str::from_utf8(bytes).map_err(|_| invalid_git_output())
}

type Files = BTreeMap<String, Option<Vec<Lines>>>;

/// How every diff here asks for hunks, so that each header names exactly
/// the lines changed: no context, no hunks fused, and no renames (a rename
/// touches both its paths), colour, external diff or text conversion.
const HUNKS: [&str; 6] = [
    "--unified=0",
    "--inter-hunk-context=0",
    "--no-renames",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
];

struct Diff {
    files: Files,
    /// The base lines beside each pure insertion into a file the base holds.
    points: BTreeMap<String, Vec<Lines>>,
    unmerged: std::collections::BTreeSet<String>,
}

fn merge_lines(current: &mut Vec<Lines>, staged: Vec<Lines>) {
    if *current == staged {
        return;
    }
    current.extend(staged);
    current.sort_unstable_by_key(|r| r.start);
    current.dedup_by(|next, prior| {
        if next.start > prior.end {
            return false;
        }
        prior.end = prior.end.max(next.end);
        true
    });
}

// With index refresh off, raw records can include paths whose timestamps
// changed but contents did not. Use raw for modes and numstat for the
// actual patch order. Both name paths verbatim with NUL delimiters.
fn parse_diff(
    mut input: impl BufRead,
    mut fingerprints: Option<(&str, &mut Fingerprints)>,
    mut insertions: Option<&mut BTreeMap<String, Vec<Lines>>>,
    include: &dyn Fn(&str) -> bool,
) -> io::Result<Diff> {
    let mut files = Files::new();
    let mut points = BTreeMap::<String, Vec<Lines>>::new();
    let mut unmerged = std::collections::BTreeSet::new();
    let mut modes = BTreeMap::new();
    let mut records = Vec::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if input.read_until(0, &mut buf)? <= 1 {
            break;
        }
        if buf.starts_with(b":") {
            let status = buf[buf.len() - 2];
            let regular = (buf.starts_with(b":100") && matches!(status, b'M' | b'D'))
                || (status == b'A' && buf.starts_with(b":000000 100"));
            let modified = regular && status == b'M';
            buf.clear();
            input.read_until(0, &mut buf)?;
            let path = buf.strip_suffix(&[0]).ok_or_else(invalid_git_output)?;
            if status == b'U' {
                unmerged.insert(utf8(path)?.to_owned());
            }
            modes.insert(path.to_owned(), (regular, status == b'T', modified));
            continue;
        }
        let entry = buf.strip_suffix(&[0]).ok_or_else(invalid_git_output)?;
        let path = entry
            .splitn(3, |&b| b == b'\t')
            .nth(2)
            .ok_or_else(invalid_git_output)?;
        let (regular, type_change, modified) = modes.remove(path).ok_or_else(invalid_git_output)?;
        let path = utf8(path)?.to_owned();
        let selected = include(&path);
        if selected {
            files.insert(path.clone(), None);
        }
        records.push((selected && regular).then_some((path, modified)));
        // Git prints a type change as separate deletion and addition patches.
        if type_change {
            records.push(None);
        }
    }

    let mut records = records.into_iter();
    let mut current = None;
    while let Some(&first) = input.fill_buf()?.first() {
        // Skip source lines directly, including very long ones.
        if !matches!(first, b'd' | b'@' | b'*') {
            input.skip_until(b'\n')?;
            continue;
        }
        buf.clear();
        input.read_until(b'\n', &mut buf)?;
        if buf.starts_with(b"diff --git ") || buf.starts_with(b"* Unmerged path ") {
            current = records.next().ok_or_else(invalid_git_output)?;
        } else if let Some(header) = buf.strip_prefix(b"@@ -")
            && let Some((path, modified)) = &current
        {
            let mut sides = header.split(|&b| b == b' ');
            let old = sides.next().unwrap_or_default();
            if old.ends_with(b",0") {
                if let Some(added) = &mut insertions
                    && let Some(new) = sides.next().and_then(|side| side.strip_prefix(b"+"))
                    && let Some(lines) = hunk_lines(new)
                {
                    added.entry(path.clone()).or_default().push(lines);
                }
                if *modified && let Some(lines) = insertion_point(old) {
                    points.entry(path.clone()).or_default().push(lines);
                }
                continue;
            }
            let Some(lines) = hunk_lines(old).map(touching) else {
                continue;
            };
            let ranges = files.get_mut(path).ok_or_else(invalid_git_output)?;
            ranges.get_or_insert_with(Vec::new).push(lines);
            // Kept under the reported range, which advice names.
            if let Some((base, evidence)) = &mut fingerprints {
                evidence.record(base, path, lines, &mut input)?;
            }
        }
    }
    if records.next().is_some() {
        return Err(invalid_git_output());
    }
    Ok(Diff {
        files,
        points,
        unmerged,
    })
}

/// The base lines on either side of a pure insertion after line N: N and
/// N + 1, as Git's merge conflicts on a change beside another. Insertions
/// far apart in one file then compare as separate, and one beside another
/// session's edit overlaps it.
fn insertion_point(old: &[u8]) -> Option<Lines> {
    let (after, 0) = hunk_side(old)? else {
        return None;
    };
    Some(Lines {
        start: after.max(1).try_into().ok()?,
        end: after.checked_add(1)?.try_into().ok()?,
    })
}

/// Changed base lines and the one after them. Git's merge conflicts on
/// changes to adjacent lines, so two sessions' changes share a line exactly
/// when they touch, whichever comes first.
fn touching(lines: Lines) -> Lines {
    Lines {
        end: lines.end.checked_add(1).unwrap_or(lines.end),
        ..lines
    }
}

fn hunk_lines(side: &[u8]) -> Option<Lines> {
    let (start, count) = hunk_side(side)?;
    Some(Lines {
        start: start.try_into().ok()?,
        end: start.checked_add(count.checked_sub(1)?)?.try_into().ok()?,
    })
}

/// One side of a hunk header, `START[,COUNT]`: its first line and how many
/// lines it spans, one when Git leaves the count out.
fn hunk_side(spec: &[u8]) -> Option<(u32, u32)> {
    let spec = str::from_utf8(spec).ok()?;
    let (start, count) = spec.split_once(',').unwrap_or((spec, "1"));
    Some((start.parse().ok()?, count.parse().ok()?))
}
