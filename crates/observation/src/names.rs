//! Names one branch removes and another still uses. Git merges the two
//! cleanly when they touch no line in common, and the code breaks. All of it
//! is read from the local repository, and none of it is ever sent.
use crate::git::{Comparison, git, landed};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

type Names = BTreeSet<String>;

/// A session's worktree, with the branch, the base and the HEAD it last
/// reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub root: PathBuf,
    pub base: String,
    pub head: String,
    pub branch: Option<String>,
}

impl Worktree {
    /// Its change since `base`, unless it has moved since it reported that:
    /// what others did between the two would look like its own.
    fn change(&self) -> Option<Change> {
        let stays = || {
            let head = run(&self.root, &["rev-parse", "--verify", "HEAD"]);
            head.is_some_and(|head| head.trim() == self.head)
        };
        let change = stays().then(|| Change::read(&self.root, &self.base, None))?;
        stays().then_some(change)
    }
}

/// What a worktree has to settle with another over `name`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Clash {
    /// The worktree this is for.
    pub root: PathBuf,
    /// It removes the name and `other` uses it, or the other way around.
    pub removes: bool,
    pub name: String,
    pub other: Other,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Other {
    Worktree(PathBuf),
    /// A pushed branch, or the default branch, by name.
    Branch(String),
}

/// What a change does to names: `gone` are those it leaves nowhere in the
/// tree, `used` those on lines it adds.
#[derive(Clone, Default)]
struct Change {
    gone: Names,
    used: Names,
}

/// Pushed branches older than this are taken as abandoned.
const RECENT_DAYS: u64 = 14;
const MAX_BRANCHES: usize = 50;
/// More than this at once is a deleted module or a new vendored one.
const MAX_GONE: usize = 200;
const MAX_DIFF: usize = 4 * 1024 * 1024;
/// Prose and data, where a word is not a name.
const NOT_CODE: &[&str] = &[
    "csv", "html", "json", "lock", "md", "mdx", "rst", "snap", "svg", "toml", "txt", "yaml", "yml",
];
/// Words that introduce the name after them, in the languages people use.
const DEFINES: &[&str] = &[
    "class",
    "const",
    "def",
    "enum",
    "fn",
    "func",
    "function",
    "interface",
    "let",
    "macro",
    "module",
    "namespace",
    "protocol",
    "static",
    "struct",
    "trait",
    "type",
    "typedef",
    "union",
    "val",
    "var",
];

/// Reads each change once, until what it is read from moves.
#[derive(Default)]
pub struct NameCheck {
    worktrees: HashMap<PathBuf, (String, Change)>,
    commits: HashMap<(String, String), Change>,
    /// The last commit of each branch, by base and tip, that landed on the
    /// trunk at the commit beside it.
    landed: (String, HashMap<(String, String), Option<String>>),
}

impl NameCheck {
    /// Every clash between `worktrees`, and between them, the default branch
    /// and recently pushed ones. Those in `changed` are read again.
    pub fn clashes(
        &mut self,
        worktrees: &[Worktree],
        changed: &BTreeSet<PathBuf>,
    ) -> BTreeSet<Clash> {
        let trunk = worktrees.first().and_then(|w| trunk(&w.root));
        let tip = trunk.as_ref().map(|(_, tip)| tip.as_str());
        if tip != Some(&self.landed.0) {
            self.landed.0 = tip.unwrap_or_default().to_owned();
            // What has all landed stays so as the trunk goes on.
            let whole =
                |(_, head): &(String, String), end: &mut Option<String>| end.as_ref() == Some(head);
            self.landed.1.retain(whole);
        }
        // What landed under other commits is the trunk's by now, however the
        // trunk has changed it since: only what comes after is still theirs.
        let worktrees: Vec<_> = worktrees
            .iter()
            .map(|w| Worktree {
                base: self.after_landing(&w.root, &w.base, &w.head),
                ..w.clone()
            })
            .collect();
        self.worktrees.retain(|root, (base, _)| {
            !changed.contains(root) && worktrees.iter().any(|w| &w.root == root && &w.base == base)
        });
        for w in &worktrees {
            if !self.worktrees.contains_key(&w.root)
                && let Some(change) = w.change()
            {
                self.worktrees
                    .insert(w.root.clone(), (w.base.clone(), change));
            }
        }
        let here: BTreeSet<_> = worktrees.iter().filter_map(|w| w.branch.as_ref()).collect();
        // One that moved says nothing until its next report.
        let worktrees: Vec<_> = worktrees
            .iter()
            .filter(|w| self.worktrees.contains_key(&w.root))
            .collect();
        let mut found = BTreeSet::new();
        for (i, a) in worktrees.iter().enumerate() {
            for b in &worktrees[i + 1..] {
                let (one, two) = (&self.worktrees[&a.root].1, &self.worktrees[&b.root].1);
                pair(
                    &mut found,
                    &a.root,
                    one,
                    Other::Worktree(b.root.clone()),
                    two,
                );
                pair(
                    &mut found,
                    &b.root,
                    two,
                    Other::Worktree(a.root.clone()),
                    one,
                );
            }
        }
        let Some(first) = worktrees.first() else {
            return found;
        };
        let mut kept = HashMap::new();
        for w in &worktrees {
            let own = &self.worktrees[&w.root].1;
            if let Some((name, tip)) = &trunk {
                let theirs = self.commit(&w.root, &w.base, tip, &mut kept);
                pair(
                    &mut found,
                    &w.root,
                    own,
                    Other::Branch(name.clone()),
                    &theirs,
                );
            }
        }
        let Some((_, trunk)) = trunk else {
            return found;
        };
        for (name, base, tip) in pushed(&first.root, &trunk) {
            // A branch checked out here is compared as its worktree.
            if here.contains(&name) {
                continue;
            }
            let base = self.after_landing(&first.root, &base, &tip);
            let made = self.commit(&first.root, &base, &tip, &mut kept);
            // One squashed as it landed can't be told by its commits: what the
            // trunk has of it by now is the trunk's.
            let left = self.commit(&first.root, &trunk, &tip, &mut kept);
            let mut theirs = Change {
                gone: made.gone.intersection(&left.gone).cloned().collect(),
                used: made.used.intersection(&left.used).cloned().collect(),
            };
            // What the trunk has removed since looks added by a branch that
            // landed before that. It is the trunk's to settle either way.
            let removes = |w: &&Worktree| !self.worktrees[&w.root].1.gone.is_disjoint(&theirs.used);
            if worktrees.iter().any(removes) {
                let since = self.commit(&first.root, &base, &trunk, &mut kept);
                theirs.used.retain(|name| !since.gone.contains(name));
            }
            for w in &worktrees {
                let own = &self.worktrees[&w.root].1;
                pair(
                    &mut found,
                    &w.root,
                    own,
                    Other::Branch(name.clone()),
                    &theirs,
                );
            }
        }
        self.commits = kept;
        found
    }

    /// Where the work from `base` to `head` that has yet to land begins.
    fn after_landing(&mut self, dir: &Path, base: &str, head: &str) -> String {
        let (tip, known) = &mut self.landed;
        let end = known
            .entry((base.to_owned(), head.to_owned()))
            .or_insert_with(|| landed(dir, base, head, tip));
        end.clone().unwrap_or_else(|| base.to_owned())
    }

    fn commit(
        &self,
        dir: &Path,
        base: &str,
        tip: &str,
        kept: &mut HashMap<(String, String), Change>,
    ) -> Change {
        let key = (base.to_owned(), tip.to_owned());
        kept.entry(key)
            .or_insert_with_key(|key| match self.commits.get(key) {
                Some(change) => change.clone(),
                None => Change::read(dir, base, Some(tip)),
            })
            .clone()
    }
}

fn pair(found: &mut BTreeSet<Clash>, root: &Path, own: &Change, other: Other, theirs: &Change) {
    for (removes, names) in [
        (true, own.gone.intersection(&theirs.used)),
        (false, own.used.intersection(&theirs.gone)),
    ] {
        found.extend(names.map(|name| Clash {
            root: root.to_owned(),
            removes,
            name: name.clone(),
            other: other.clone(),
        }));
    }
}

impl Change {
    /// The change from `base` to `tip`, or to the worktree at `dir` with
    /// its new files. Nothing when Git can't say.
    fn read(dir: &Path, base: &str, tip: Option<&str>) -> Self {
        let mut args = vec![
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "-U0",
            base,
        ];
        args.extend(tip);
        args.push("--");
        let Some(diff) = run(dir, &args) else {
            return Self::default();
        };
        let (mut removed, mut change) = (Names::new(), Self::default());
        let mut code = false;
        for line in diff.lines() {
            if let Some(path) = line.strip_prefix("--- ").or(line.strip_prefix("+++ ")) {
                // Of a deleted file only the old side names a path.
                if path != "/dev/null" {
                    code = is_code(path);
                }
            } else if let Some(text) = line.strip_prefix('-').filter(|_| code) {
                removed.extend(names(text));
            } else if let Some(text) = line.strip_prefix('+').filter(|_| code) {
                change.used.extend(words(text).map(str::to_owned));
            }
        }
        if tip.is_none() {
            change.used.extend(untracked(dir));
        }
        removed.retain(|name| !change.used.contains(name));
        if !removed.is_empty() && removed.len() <= MAX_GONE {
            change.gone = missing(dir, tip, removed);
        }
        change
    }
}

/// Which of `names` are nowhere in the code at `tip`, or in the worktree.
fn missing(dir: &Path, tip: Option<&str>, mut names: Names) -> Names {
    let mut args = vec!["grep", "-I", "-h", "-o", "-w", "-F"];
    if tip.is_none() {
        args.push("--untracked");
    }
    for name in &names {
        args.extend(["-e", name]);
    }
    args.extend(tip);
    // A README that says the name is gone doesn't use it.
    let prose: Vec<String> = NOT_CODE
        .iter()
        .map(|extension| format!(":(exclude,icase)*.{extension}"))
        .collect();
    args.push("--");
    args.extend(prose.iter().map(String::as_str));
    let output = git(dir).args(&args).output();
    // Exit code 1 is no match at all; anything else proves nothing.
    let Some(output) = output
        .ok()
        .filter(|o| matches!(o.status.code(), Some(0 | 1)))
    else {
        return Names::new();
    };
    let left: BTreeSet<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    names.retain(|name| !left.contains(name));
    names
}

fn untracked(dir: &Path) -> Names {
    let files = run(dir, &["ls-files", "--others", "--exclude-standard", "-z"]).unwrap_or_default();
    let mut used = Names::new();
    let mut read = 0;
    for file in files.split('\0').filter(|f| !f.is_empty() && is_code(f)) {
        let path = dir.join(file);
        let size = path
            .symlink_metadata()
            .ok()
            .filter(std::fs::Metadata::is_file);
        read += size.map_or(MAX_DIFF, |m| usize::try_from(m.len()).unwrap_or(MAX_DIFF));
        if read < MAX_DIFF
            && let Ok(text) = std::fs::read_to_string(path)
        {
            used.extend(words(&text).map(str::to_owned));
        }
    }
    used
}

/// The default branch the sessions compare with: its name and commit.
fn trunk(dir: &Path) -> Option<(String, String)> {
    let selected = Comparison::Automatic.resolve(dir).ok()?;
    let tip = run(dir, &["rev-parse", "--verify", &selected.base])?;
    Some((selected.branch?, tip.trim().to_owned()))
}

/// Recently pushed branches the trunk lacks: name, merge base and commit.
fn pushed(dir: &Path, trunk: &str) -> Vec<(String, String, String)> {
    let format = "--format=%(refname:lstrip=3) %(objectname) %(committerdate:unix)";
    let lines = run(
        dir,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            &format!("--no-merged={trunk}"),
            format,
            "refs/remotes",
        ],
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    lines
        .unwrap_or_default()
        .lines()
        .take(MAX_BRANCHES)
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let (name, tip) = (parts.next()?, parts.next()?);
            let at: u64 = parts.next()?.parse().ok()?;
            let base = run(dir, &["merge-base", trunk, tip])?;
            (name != "HEAD" && at + RECENT_DAYS * 86_400 > now)
                .then(|| (name.to_owned(), base.trim().to_owned(), tip.to_owned()))
        })
        .collect()
}

fn run(dir: &Path, args: &[&str]) -> Option<String> {
    let output = git(dir)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .ok()?;
    (output.status.success() && output.stdout.len() <= MAX_DIFF)
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn is_code(path: &str) -> bool {
    let extension = Path::new(path.trim_end_matches('\t')).extension();
    extension.is_some_and(|e| !NOT_CODE.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| word.len() >= 4 && !word.starts_with(|c: char| c.is_ascii_digit()))
}

/// The words of a removed line that are surely names: written as only names
/// are, as `LISTED`, `article_row` or `articleRow`, or defined there. Any
/// other may be a word of a comment.
fn names(line: &str) -> BTreeSet<String> {
    let mut before = "";
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .filter(|word| {
            let defined = DEFINES.contains(&std::mem::replace(&mut before, word));
            let shaped = word.contains('_') || word.chars().skip(1).any(char::is_uppercase);
            word.len() >= 4
                && !word.starts_with(|c: char| c.is_ascii_digit())
                && (defined || shaped)
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests;
