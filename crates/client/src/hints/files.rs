use super::Hint;
use crate::discovery::git_bounded;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub(super) fn current(root: &Path, hint: Hint) -> io::Result<Option<String>> {
    let (kind, name) = hint.location();
    let raw = config_dir(root, kind, false).and_then(|dir| read(&dir.join(format!("{name}.yaml"))));
    match raw {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn history(root: &Path, hint: Hint) -> io::Result<Value> {
    let path = hint.path();
    let log = git_bounded(
        root,
        &[
            "log",
            "--no-show-signature",
            "-12",
            "--format=%H %cs",
            "--",
            &path,
        ],
        4096,
    )
    .unwrap_or_default();
    let mut rows = vec![];
    for line in log.lines() {
        let Some((hash, date)) = line.split_once(' ') else {
            continue;
        };
        let Some(raw) = git_bounded(
            root,
            &["cat-file", "blob", &format!("{hash}:{path}")],
            16384,
        ) else {
            continue;
        };
        if let Ok(doc) = hint.describe(&raw) {
            rows.push(json!({"hash":hash,"date":date,"text":doc["text"]}));
        }
    }
    Ok(json!(rows))
}

/// Replace only the instruction scalar. Reparse and compare the selector
/// before offering the result. Unusual flow mappings stay read-only.
pub(super) fn revised(hint: Hint, raw: &str, text: &str) -> io::Result<String> {
    let error = || io::Error::other("Use a top-level instructions field in block YAML");
    let start = raw
        .match_indices("instructions:")
        .find(|(i, _)| *i == 0 || raw[..*i].ends_with('\n'))
        .ok_or_else(error)?
        .0;
    let rest = &raw[start..];
    let header = rest.split_inclusive('\n').next().ok_or_else(error)?;
    let mut end = header.len();
    // A hash inside a quoted instruction belongs to the old value.
    let quoted = header["instructions:".len()..]
        .trim_start()
        .starts_with(['\'', '"']);
    let comment = header
        .trim_end()
        .split_once(" #")
        .filter(|_| !quoted)
        .map_or(String::new(), |(_, c)| format!(" #{c}"));
    for line in rest[end..].split_inclusive('\n') {
        if !line.starts_with(' ') && !line.trim().is_empty() {
            break;
        }
        end += line.len();
    }
    let body = text
        .trim_end()
        .lines()
        .map(|l| format!("  {l}\n"))
        .collect::<String>();
    let yaml = format!(
        "{}instructions: |{comment}\n{body}{}",
        &raw[..start],
        &rest[end..]
    );
    if yaml.len() > 16384 {
        return Err(io::Error::other("File exceeds 16 KiB"));
    }
    let changed = hint.describe(&yaml)?;
    if changed["text"].as_str().map(str::trim) != Some(text.trim()) {
        return Err(error());
    }
    Ok(yaml)
}

pub(super) fn save(root: &Path, hint: Hint, expected: Option<&str>, yaml: &str) -> io::Result<()> {
    let (kind, name) = hint.location();
    let dir = config_dir(root, kind, true)?;
    let path = dir.join(format!("{name}.yaml"));
    let tmp = dir.join(format!(
        ".hint-{}",
        crate::live::unique_id().map_err(io::Error::other)?
    ));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(yaml.as_bytes())?;
        file.sync_all()?;
        if current(root, hint)?.as_deref() != expected {
            return Err(io::Error::other("File changed. Reload before saving."));
        }
        if expected.is_some() {
            file.set_permissions(path.symlink_metadata()?.permissions())?;
            fs::rename(&tmp, path)
        } else {
            fs::hard_link(&tmp, path)
        }
    })();
    let _ = fs::remove_file(tmp);
    result
}

pub(super) fn config_dir(root: &Path, kind: &str, create: bool) -> io::Result<PathBuf> {
    let mut dir = root.to_owned();
    for part in [".substate", kind] {
        dir.push(part);
        if create
            && let Err(e) = fs::create_dir(&dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
        if !dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("expected real .substate directories"));
        }
    }
    Ok(dir)
}

pub(super) fn read(path: &Path) -> io::Result<String> {
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let mut text = String::new();
    fs::File::from(rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?)
    .take(16385)
    .read_to_string(&mut text)?;
    if text.len() > 16384 {
        return Err(io::Error::other("file exceeds 16 KiB"));
    }
    Ok(text)
}
