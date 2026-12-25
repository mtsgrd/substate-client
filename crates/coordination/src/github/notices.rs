use super::{Active, Deliveries};
use crate::{is_lockfile, ranges::Ranges};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::github::{Kind, Notice, Status};
use substate_protocol::{Lines, SessionId, WorkingSet};

pub(super) struct Target<'a> {
    pub slug: &'a str,
    pub branch: &'a str,
    pub head: &'a str,
    pub position: u64,
    pub default: bool,
}

impl Target<'_> {
    fn notice(&self, kind: Kind) -> Notice {
        Notice {
            position: self.position,
            kind,
            head: self.head.into(),
            branch: self.branch.into(),
            path: None,
            lines: None,
        }
    }

    fn participants<'a>(
        &'a self,
        active: &'a Active,
    ) -> impl Iterator<Item = (&'a SessionId, &'a WorkingSet)> {
        active.iter().filter(|(_, work)| {
            work.git
                .as_ref()
                .is_none_or(|git| git.slug.eq_ignore_ascii_case(self.slug))
        })
    }

    pub fn landed(
        &self,
        active: &Active,
        before: &str,
        files: &BTreeMap<String, Option<Vec<Lines>>>,
    ) -> Deliveries {
        let mut out = Vec::new();
        for (session, work) in self.participants(active) {
            // The push's lines are on the commit it started from, never its
            // head, so only work on that base compares, and none at the head.
            if work.base != before || work.git.as_ref().is_some_and(|git| git.head == self.head) {
                continue;
            }
            // Only lines both sides changed are advice; a shared file alone
            // is a path, which picks no one.
            for (path, local) in &work.files {
                let (Some(a), Some(Some(b))) = (local, files.get(path)) else {
                    continue;
                };
                if is_lockfile(path) {
                    continue;
                }
                let a = Ranges::new(a, None, 0);
                let b = Ranges::new(b, None, 0);
                for lines in Ranges::segments([&a, &b].into_iter()) {
                    if a.first(lines.start).is_some() && b.first(lines.start).is_some() {
                        // The push names only lines it changed. Where it ends
                        // first, add the one after them, as a report has it.
                        let next = lines.end.saturating_add(1);
                        let end = if a.first(next).is_some() {
                            next
                        } else {
                            lines.end
                        };
                        let lines = Lines { end, ..lines };
                        out.push((
                            session.clone(),
                            Notice {
                                path: Some(path.clone()),
                                lines: Some(lines),
                                ..self.notice(Kind::Landed)
                            },
                        ));
                    }
                }
            }
        }
        out
    }

    /// The one session on this branch whose HEAD is this commit.
    fn owner<'a>(&'a self, active: &'a Active) -> Option<&'a SessionId> {
        crate::routing::owner(self.branch, self.head, self.participants(active))
    }

    /// A result on the default branch, told as a note to every session
    /// whose work is built on its head (its merge base is that head): red
    /// when it fails, green to those told red when it recovers. The session
    /// sitting on the head hears its health key instead.
    pub fn checks(
        &self,
        active: &Active,
        status: Status,
        informed: &mut BTreeSet<SessionId>,
    ) -> Deliveries {
        if !self.default || !matches!(status, Status::Failed | Status::Passed) {
            return Vec::new();
        }
        let owner = self.owner(active);
        let mut out = Vec::new();
        for (id, work) in self.participants(active) {
            if owner == Some(id) {
                continue;
            }
            let kind = match status {
                Status::Failed if work.base == self.head => {
                    informed.insert(id.clone());
                    Kind::Red
                }
                Status::Passed if informed.contains(id) => Kind::Green,
                _ => continue,
            };
            out.push((id.clone(), self.notice(kind)));
        }
        if status == Status::Passed {
            informed.clear();
        }
        out
    }

    /// A push to another branch while the default branch is red: the
    /// pushing session is told if its work descends from the red head.
    pub fn builds_on_red(
        &self,
        active: &Active,
        red: &Self,
        informed: &mut BTreeSet<SessionId>,
    ) -> Deliveries {
        let Some(id) = self.owner(active) else {
            return Vec::new();
        };
        if active[id].base != red.head || !informed.insert(id.clone()) {
            return Vec::new();
        }
        vec![(id.clone(), red.notice(Kind::Red))]
    }
}
