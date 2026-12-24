//! Volatile evidence for edits that leave the same base lines covered.
//! Never put these values in working sets, checkpoints or diagnostics.
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, BufRead};
use std::sync::Arc;
use substate_protocol::Lines;

/// Only comparable for the same base, path and range on one uninterrupted watch.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HunkFingerprint(u64);

/// Observer-local hashes of complete, tracked worktree hunks. No source,
/// paths or diff text are stored here. Cloning shares the immutable entries.
#[derive(Clone, Default)]
pub struct Fingerprints {
    keys: RandomState,
    entries: Arc<BTreeMap<u64, HunkFingerprint>>,
    dirty: Arc<BTreeSet<u64>>,
    head: Arc<str>,
}

impl Fingerprints {
    /// Partial hunks, pure insertions, deletions and non-text changes do not
    /// establish which disputed lines were edited. Return None in those cases.
    pub fn get(&self, base: &str, path: &str, lines: Lines) -> Option<HunkFingerprint> {
        self.entries.get(&self.key(base, path, lines)).copied()
    }

    /// The path holds edits that no commit has. False proves nothing: its
    /// history may be ambiguous or unread. Check the report's origins first.
    pub fn dirty(&self, path: &str) -> bool {
        self.dirty.contains(&self.keys.hash_one(path))
    }

    /// The commit checked out during the scan. Empty before the first.
    pub fn head(&self) -> &str {
        &self.head
    }

    pub(crate) fn mark_head(&mut self, head: &str) {
        self.head = head.into();
    }

    pub(crate) fn mark_dirty(&mut self, paths: &BTreeSet<String>) {
        self.dirty = Arc::new(paths.iter().map(|path| self.keys.hash_one(path)).collect());
    }

    fn key(&self, base: &str, path: &str, lines: Lines) -> u64 {
        self.keys.hash_one((base, path, lines.start, lines.end))
    }

    pub(crate) fn fresh(&self) -> Self {
        Self {
            keys: self.keys.clone(),
            entries: Arc::default(),
            dirty: Arc::default(),
            head: Arc::default(),
        }
    }

    pub(crate) fn replace(&mut self, next: Self) -> bool {
        let changed = self.entries != next.entries || self.head != next.head;
        *self = next;
        changed
    }

    // Consume only this zero-context hunk. Hash the replacement bytes, not
    // the header (post-image line numbers shift with unrelated edits above).
    pub(crate) fn record(
        &mut self,
        base: &str,
        path: &str,
        lines: Lines,
        input: &mut impl BufRead,
    ) -> io::Result<()> {
        let key = self.key(base, path, lines);
        let mut hash = self.keys.build_hasher();
        hash.write_u64(key);
        let mut added = false;
        while let Some(&first) = input.fill_buf()?.first() {
            match first {
                b'-' => {
                    input.skip_until(b'\n')?;
                }
                b'+' | b'\\' => {
                    added |= first == b'+';
                    // Include Git's missing-newline marker. Stream long
                    // lines through the reader without buffering a hunk.
                    loop {
                        let chunk = input.fill_buf()?;
                        if chunk.is_empty() {
                            break;
                        }
                        let end = chunk.iter().position(|&b| b == b'\n');
                        let len = end.map_or(chunk.len(), |i| i + 1);
                        hash.write(&chunk[..len]);
                        input.consume(len);
                        if end.is_some() {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
        if added {
            Arc::make_mut(&mut self.entries).insert(key, HunkFingerprint(hash.finish()));
        }
        Ok(())
    }
}
