//! Explicit, local setup. Neither command needs a login or a running daemon.
use crate::update::trusted;
use std::env;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const GUIDE: &[u8] = include_bytes!("../SKILL.md");

/// The guide's name and folder. Codex 0.179 lists a skill by name, without
/// its description, so the name itself says when to open it.
const NAME: &str = "substate-before-coding";

/// The name up to 0.1.17, which Codex didn't open.
const FORMER: &str = "substate";

// Size and SHA-256 of each SKILL.md a release shipped, newest first. A
// release build refuses a guide missing here (substate/scripts/bundle.py),
// so each release can replace the one before. Never trust a heading, a
// version string or a marker alongside a potentially edited guide.
const RELEASED: &[(u64, &str)] = &[
    // 0.1.23
    (
        21359,
        "14ccfb7c7c2df97c910e65f64abea502561e52c61132febd22ff980369086041",
    ),
    // 0.1.22
    (
        21168,
        "131a3b1dd995b32d663793aabf2224c169e7f8fe2d8746a0dbb789ff00127c10",
    ),
    // 0.1.20
    (
        20684,
        "52a4228024c0880bb060c5ceb70d6f5c4355a2332961e733e5ada6bad73dcd40",
    ),
    // 0.1.18
    (
        20602,
        "d9c88657620affcb73f9ea18d88d99d07cee0bb25c14c6606f6ad0cd942d3e00",
    ),
    // 0.1.16
    (
        20588,
        "002f0afedf01d4aab2e1b9d12523d5f9f81bd7758b2a9d1ae68801fb678946c4",
    ),
    // 0.1.15
    (
        20398,
        "c875f1ba2bb37385b6a81b50df503869cb0e0721fbec04066689ca2271344373",
    ),
    // 0.1.13
    (
        20105,
        "32a63eb518f59a7fef8838ea777e8f2910a30c1e7d58e9ba0da295ed7c3942d0",
    ),
    // 0.1.12
    (
        19550,
        "44ab1be69f73ea7f2fc18bbe1bb9ff539fdcfa46cdf7e57939fb66b5f90d6c27",
    ),
    // 0.1.9
    (
        18738,
        "6847241e8632f29aa6131beaf4b73d0695857e800b71d1b503541067f91ab3c4",
    ),
    // 0.1.7
    (
        18744,
        "ef504f21f23e2b51f55f8bd6f1063b9ec0a3b423d7b51d44874ea1db64f0eedc",
    ),
    // 0.1.6
    (
        18721,
        "6c874a3da58ea8448b9b0339c37ee9c6b91993f21b26b8b86788b03b6f1ed6b1",
    ),
    // 0.1.5
    (
        18650,
        "2308e5601285bdfbec9adf036c5cdcf9554652ed3f4d9c28953cb1a09d849916",
    ),
    // 0.1.4
    (
        18362,
        "065e0feeb2acd5ad90a9be8c803e41743da8f3c3c4f4992231826a08c6f9aa8b",
    ),
    // 0.1.3
    (
        17278,
        "79af8fc246746c1b8e34c4ac3d8174780adb42f4c7bfaa76ee2ff2339d958c5e",
    ),
    // 0.1.2
    (
        17003,
        "312167a79c014516e432d029c5028a170e2407289fbbcd91bbd5203e31446fb9",
    ),
    // 0.1.1
    (
        15245,
        "b9a299d25512007dcf39da01e0a7d7dc5cc1d8fc986fbb7017ca7bd63a25445f",
    ),
    // 0.1.0. Numbers restarted here on 23 December 2026: the versions below,
    // and any other comment's up to 0.8.0, are from the first numbering.
    // 0.8.0 shipped this same guide.
    (
        15124,
        "187cd2a15615afc36565026b1f7a6d6ede2d4889a3965b8dba380edde05bff0d",
    ),
    // 0.7.0
    (
        14892,
        "6eb478dda2a9b3e67dc4af74d529f1444ac12c79ccaa37d511e6e7c33a115b28",
    ),
    // 0.6.0
    (
        12554,
        "b59ed05c5a5ea66260d315bdfbc0ed99d1c12e843045db57fce23be4efe9e301",
    ),
    // 0.5.1
    (
        9594,
        "40751e7df5a8290a98e231f0884480b272e6fdef99e28fdcef51517785263087",
    ),
    // 0.5.0
    (
        9020,
        "5a2433297ed7eb89f1cb06264e409242ad2b676d1ceaa2c487b98006e2b6a1dc",
    ),
    // 0.4.2
    (
        9036,
        "654297dd76ec3f90ac75239e145cb448d441fc81635e5875595629cd8a9fcda1",
    ),
    // 0.4.0 and 0.4.1
    (
        8438,
        "8439211b194fa52bdfda0322ede9bdb0b6e68e612c6f870fdb301730c4d7f8b9",
    ),
    // 0.3.1
    (
        6453,
        "dc4946d4fc2bc4f3b555b05fbc4bd32a3335dbf4e75792af3352c40a124f80ab",
    ),
    // 0.3.0
    (
        6261,
        "619780495583ae8a49fe8c7c25971a2b611dcbf81e384259468ead8cb7f37517",
    ),
    // 0.2.1
    (
        5396,
        "2eb9d3390dfd8702da165064182c0c8cf68b2c3fd1139804591a259d5db313b6",
    ),
    // 0.1.0 to 0.2.0
    (
        3897,
        "432a840bc00c3e9d7ee449fac5a7157540def53d583e80a2ee6447fc900a3a07",
    ),
    // development
    (
        3372,
        "9a24e51af0e6c31398be1f77da4340a0a372453df0506611d727ff52c59e367e",
    ),
    // development
    (
        2165,
        "662d76ecf55304d6597e4bf13f0788cc47e93afcbf673db3b3c3cfd2e5b163f8",
    ),
    // development
    (
        1898,
        "36033c686176c24fc3a9ae27ce7c5e6687e65d812f6f7bc0354de164aaffeef7",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Install,
    Uninstall,
}

// A trailing slash on Unix makes even symlink_metadata follow the final link.
fn location(var: &str, fallback: Option<PathBuf>) -> io::Result<PathBuf> {
    let path = env::var_os(var)
        .map(PathBuf::from)
        .or(fallback)
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| io::Error::other(format!("expected an absolute {var}")))?;
    Ok(path.components().collect())
}

struct Tool {
    name: &'static str,
    config: PathBuf,
    /// Holds its skills.
    root: PathBuf,
}

impl Tool {
    fn has_guide(&self) -> bool {
        let skills = self.root.join("skills");
        [NAME, FORMER]
            .iter()
            .any(|name| skills.join(name).join("SKILL.md").is_file())
    }
}

fn tools(home: &Path) -> io::Result<[Tool; 2]> {
    let codex = location("CODEX_HOME", Some(home.join(".codex")))?;
    let claude = location("CLAUDE_CONFIG_DIR", Some(home.join(".claude")))?;
    Ok([
        Tool {
            name: "Codex",
            config: codex,
            // Codex reads this directory even with a custom CODEX_HOME.
            root: home.join(".agents"),
        },
        Tool {
            name: "Claude Code",
            root: claude.clone(),
            config: claude,
        },
    ])
}

/// What a person's own instructions say to have every session use Substate.
/// With the skill alone, most sessions never open it (`evals/shared`).
pub(super) const LINE: &str = "Several agents work at once in my Git repositories, coordinated with \
Substate. Follow the substate-before-coding skill before you start coding in one.";

/// The user's own instructions for each tool that has the skill, where they
/// don't mention Substate yet. Only looks: the user decides, and their agent
/// writes.
pub(super) fn unmentioned() -> io::Result<Vec<PathBuf>> {
    let mut files = vec![];
    for tool in tools(&location("HOME", None)?)? {
        if !tool.config.is_dir() || !tool.has_guide() {
            continue;
        }
        let read = |name: &str| {
            let file = tool.config.join(name);
            let text = fs::read(&file).unwrap_or_default();
            (file, String::from_utf8_lossy(&text).to_lowercase())
        };
        let (file, text) = if tool.name == "Codex" {
            // Codex reads an override in place of the ordinary file.
            let over = read("AGENTS.override.md");
            if over.1.trim().is_empty() {
                read("AGENTS.md")
            } else {
                over
            }
        } else {
            read("CLAUDE.md")
        };
        if !text.contains("substate") {
            files.push(file);
        }
    }
    Ok(files)
}

/// Bring the guides that are here to this release's, after an update. One
/// that isn't installed stays so, and one the user edited stays as it is.
pub(super) fn refresh() -> io::Result<()> {
    for tool in tools(&location("HOME", None)?)? {
        if tool.has_guide() {
            let _ = manage(&tool.config, &tool.root, Action::Install);
        }
    }
    Ok(())
}

pub(super) fn run(words: &[&str]) -> io::Result<()> {
    let action = match words {
        ["install"] => Action::Install,
        ["uninstall"] => Action::Uninstall,
        _ => return Err(io::Error::other("usage: substate skills install|uninstall")),
    };
    let home = location("HOME", None)?;
    if !directory(&home, false)? {
        return Err(io::Error::other("HOME does not exist"));
    }
    let mut out = io::stdout().lock();
    let mut errors = Vec::new();
    // Uninstall can still find the guide after the tool itself was removed.
    for Tool { name, config, root } in tools(&home)? {
        match manage(&config, &root, action) {
            Ok(status) => writeln!(out, "{name} skill: {status}")?,
            Err(why) => errors.push(format!("{name} skill: {why}")),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(errors.join("\n")))
    }
}

// Check each component before descending. Never follow a symlink, take over
// a shared directory or adjust permissions on the user's existing files.
fn directory(path: &Path, create: bool) -> io::Result<bool> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() && trusted(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other(
            "expected an owned, non-symlink skill directory without shared write access",
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn manage(config: &Path, root: &Path, action: Action) -> io::Result<&'static str> {
    let install = action == Action::Install;
    if install && !directory(config, false)? {
        return Ok("tool not detected. Open it first, then retry.");
    }
    // Only the shared Codex root may need creating. Never create an agent config.
    if (!install || root != config) && !directory(root, install)? {
        return Ok("not installed");
    }
    let skills = root.join("skills");
    if !directory(&skills, install)? {
        return Ok("not installed");
    }
    // Checked before anything is written: an edited guide stays under its
    // former name, and a second one never joins it.
    let former = skills.join(FORMER);
    let renamed = directory(&former, false)?
        && known(&former.join("SKILL.md"), RELEASED)
            .map_err(|e| io::Error::other(format!("{}: {e}", former.display())))?
            .is_some();
    let folder = skills.join(NAME);
    let status = if directory(&folder, install)? {
        update(&folder, action, RELEASED)?
    } else {
        "not installed"
    };
    if !renamed {
        return Ok(status);
    }
    update(&former, Action::Uninstall, RELEASED)?;
    Ok(if install {
        "updated, and now named substate-before-coding"
    } else {
        "uninstalled"
    })
}

// Whether `file` is a guide a release shipped. Only one of a released
// guide's size is read for its checksum.
fn previous(file: &Path, len: u64, releases: &[(u64, &str)]) -> io::Result<bool> {
    if !releases.iter().any(|&(size, _)| size == len) {
        return Ok(false);
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, &fs::read(file)?);
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    Ok(releases
        .iter()
        .any(|&(size, sha)| size == len && sha == hex))
}

// The guide in `file`, if there is one, and whether it is this release's.
// Fails on one no release shipped.
fn known(file: &Path, releases: &[(u64, &str)]) -> io::Result<Option<(fs::Metadata, bool)>> {
    let meta = match file.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.nlink() != 1 || !trusted(&meta) {
        return Err(io::Error::other("unsafe SKILL.md. Left it unchanged"));
    }
    let current = meta.len() == GUIDE.len() as u64 && fs::read(file)? == GUIDE;
    if !current && !previous(file, meta.len(), releases)? {
        return Err(io::Error::other(
            "unrecognised or edited SKILL.md. Left it unchanged. Review it before retrying",
        ));
    }
    Ok(Some((meta, current)))
}

fn update(folder: &Path, action: Action, releases: &[(u64, &str)]) -> io::Result<&'static str> {
    let file = folder.join("SKILL.md");
    let Some((meta, current)) = known(&file, releases)? else {
        if action == Action::Uninstall {
            return Ok("not installed");
        }
        publish(&file, None)?;
        return Ok("installed");
    };
    if action == Action::Install {
        if current {
            return Ok("already installed");
        }
        publish(&file, Some(&meta))?;
        return Ok("updated");
    }
    recheck(&file, &meta)?;
    fs::remove_file(file)?;
    // Preserve other files, even in the Substate skill's own directory.
    match fs::remove_dir(folder) {
        Err(e) if e.kind() != ErrorKind::DirectoryNotEmpty => Err(e),
        _ => Ok("uninstalled"),
    }
}

// A concurrent edit or replacement during verification must not be lost.
fn recheck(file: &Path, before: &fs::Metadata) -> io::Result<()> {
    let after = file.symlink_metadata()?;
    let stamp = |m: &fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    if stamp(&after) != stamp(before) {
        return Err(io::Error::other("SKILL.md changed. Left it unchanged"));
    }
    Ok(())
}

// Stage beside the destination so a short write leaves the old guide intact.
// A first install must also fail if another file appeared in the meantime.
fn publish(file: &Path, before: Option<&fs::Metadata>) -> io::Result<()> {
    let id = crate::live::unique_id().map_err(io::Error::other)?;
    let tmp = file.with_file_name(format!(".substate-{id}.tmp"));
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        out.write_all(GUIDE)?;
        out.sync_all()?;
        if let Some(meta) = before {
            recheck(file, meta)?;
            fs::rename(&tmp, file)
        } else {
            fs::hard_link(&tmp, file)
        }
    })();
    let _ = fs::remove_file(tmp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::{Install, Uninstall};
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn apply(home: &Path, action: Action) -> io::Result<()> {
        manage(home, &home.join(".tool"), action).map(|_| ())
    }

    /// What an action says of a guide that held this, and what is left. The
    /// text `bundled v1` is a previous release.
    fn updated(held: &[u8], action: Action) -> (Option<&'static str>, Option<Vec<u8>>) {
        let released = "27c2b45c9eccb85da2568339dd4931a330320928f0ebfc966f98e548031320ee";
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("SKILL.md");
        fs::write(&path, held).unwrap();
        let said = update(temp.path(), action, &[(11, released)]);
        (said.ok(), fs::read(path).ok())
    }

    #[test]
    fn upgrades_or_removes_only_an_exact_previous_release() {
        let (old, edited) = (&b"bundled v1\n"[..], &b"bundled v2\n"[..]);
        for (held, action, said, left) in [
            (old, Install, Some("updated"), Some(GUIDE)),
            (GUIDE, Install, Some("already installed"), Some(GUIDE)),
            (old, Uninstall, Some("uninstalled"), None),
            (edited, Install, None, Some(edited)),
            (edited, Uninstall, None, Some(edited)),
        ] {
            assert_eq!(updated(held, action), (said, left.map(<[u8]>::to_vec)));
        }
    }

    #[test]
    fn the_guide_and_the_line_carry_the_folders_name() {
        let head = format!("---\nname: {NAME}\n");
        assert!(GUIDE.starts_with(head.as_bytes()));
        assert!(LINE.contains(&format!("the {NAME} skill")));
    }

    #[test]
    fn a_personal_guide_that_appears_during_setup_wins() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("SKILL.md");
        fs::write(&path, GUIDE).unwrap();
        let before = path.symlink_metadata().unwrap();
        fs::write(&path, "mine").unwrap();
        for expected in [None, Some(&before)] {
            assert!(publish(&path, expected).is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
            assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn refuses_redirects_at_every_level_even_to_a_matching_skill() {
        let skill = PathBuf::from(format!(".tool/skills/{NAME}/SKILL.md"));
        for path in skill.ancestors().filter(|path| *path != Path::new("")) {
            let (home, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            apply(other.path(), Install).unwrap();
            fs::create_dir_all(home.path().join(path).parent().unwrap()).unwrap();
            symlink(other.path().join(path), home.path().join(path)).unwrap();
            assert!(apply(home.path(), Install).is_err());
            assert!(apply(home.path(), Uninstall).is_err());
            assert_eq!(fs::read(other.path().join(&skill)).unwrap(), GUIDE);
        }
    }

    /// A home with the skill in it, and where.
    fn installed() -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        apply(home.path(), Install).unwrap();
        let skill = home.path().join(format!(".tool/skills/{NAME}/SKILL.md"));
        (home, skill)
    }

    #[test]
    fn refuses_a_skill_directory_others_can_write() {
        let (home, skill) = installed();
        let shared = fs::Permissions::from_mode(0o777);
        fs::set_permissions(home.path().join(".tool/skills"), shared).unwrap();
        assert!(apply(home.path(), Uninstall).is_err());
        assert!(skill.exists());
    }

    #[test]
    fn refuses_a_hard_link() {
        let (home, skill) = installed();
        fs::hard_link(&skill, home.path().join("linked")).unwrap();
        assert!(apply(home.path(), Install).is_err());
        assert!(apply(home.path(), Uninstall).is_err());
        assert!(skill.exists());
    }
}
