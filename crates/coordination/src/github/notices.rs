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
    fn notice(&self, kind: Kind, wake: bool) -> Notice {
        Notice {
            position: self.position,
            kind,
            wake,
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
            if work.base == self.head || work.git.as_ref().is_some_and(|git| git.head == self.head)
            {
                continue;
            }
            for (path, local) in &work.files {
                let Some(changed) = files.get(path) else {
                    continue;
                };
                let notice = Notice {
                    path: Some(path.clone()),
                    ..self.notice(Kind::Landed, false)
                };
                let mut shared = false;
                if work.base == before
                    && !is_lockfile(path)
                    && let (Some(a), Some(b)) = (local, changed)
                {
                    let a = Ranges::new(a.clone(), None, 0);
                    let b = Ranges::new(b.clone(), None, 0);
                    for lines in Ranges::segments([&a, &b].into_iter()) {
                        if a.first(lines.start).is_some() && b.first(lines.start).is_some() {
                            shared = true;
                            out.push((
                                session.clone(),
                                Notice {
                                    lines: Some(lines),
                                    wake: true,
                                    ..notice.clone()
                                },
                            ));
                        }
                    }
                }
                if !shared {
                    out.push((session.clone(), notice));
                }
            }
        }
        out
    }

    pub fn checks(
        &self,
        active: &Active,
        status: Status,
        changed: &BTreeSet<String>,
        informed: &mut BTreeSet<SessionId>,
    ) -> Deliveries {
        if !matches!(status, Status::Failed | Status::Passed) {
            return Vec::new();
        }
        // A path match can suggest impact, never responsibility.
        let mut candidates = self.participants(active).filter_map(|(id, work)| {
            let git = work.git.as_ref()?;
            (git.branch.as_deref() == Some(self.branch) && git.head == self.head).then_some(id)
        });
        let owner = candidates.next().filter(|_| candidates.next().is_none());
        let mut out = Vec::new();
        for (id, work) in self.participants(active) {
            let own = owner == Some(id);
            let kind = match status {
                Status::Failed
                    if self.default && (own || work.files.keys().any(|p| changed.contains(p))) =>
                {
                    informed.insert(id.clone());
                    Kind::Red
                }
                Status::Failed if own => Kind::Failed,
                Status::Passed if self.default && informed.contains(id) => Kind::Green,
                Status::Passed if own => Kind::Passed,
                _ => continue,
            };
            out.push((
                id.clone(),
                self.notice(kind, own && status == Status::Failed),
            ));
        }
        if self.default && status == Status::Passed {
            informed.clear();
        }
        out
    }
}
