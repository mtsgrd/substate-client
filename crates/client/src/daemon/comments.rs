//! Tells a session the comments on code it works on. The service says which
//! are on its paths and what it has heard; Git here says where their lines
//! are now. A comment on lines the session changes wakes it, and any other
//! rides along with the next wake or is read before a push.
use super::{Action, Peer, Subscription};
use crate::{live::Live, state::Session, state::State};
use std::collections::BTreeMap;
use std::path::Path;
use substate_client::output::comments::{self as output, Said};
use substate_observation::Place;
use substate_protocol::{
    Lines, SessionId, WorkingSet,
    comments::{Comment, Heard, MAX_PATHS, Operation},
};

/// The comments one wake carries.
const SHOWN: usize = 3;
/// Answers kept before starting over, as for deploys.
const KEPT: usize = 4096;

/// What a session last asked about, and what the service said is there.
struct Near {
    paths: Vec<String>,
    comments: Vec<Comment>,
}

/// A path, the commit and lines a comment names, and the commit now.
type Asked = (String, String, u32, u32, String);

#[derive(Default)]
pub(super) struct Comments {
    near: BTreeMap<SessionId, Near>,
    /// Commits never change, so neither does where their lines went.
    places: BTreeMap<Asked, Place>,
}

/// What a wake or a read says of comments, and what is heard once printed.
#[derive(Default)]
pub(super) struct News {
    pub text: String,
    pub wakes: bool,
    pub heard: Vec<Heard>,
}

fn paths(work: &WorkingSet) -> impl Iterator<Item = &String> {
    work.files.keys().take(MAX_PATHS)
}

/// The work a session last reported from its worktree.
fn work<'a>(live: &'a Live, session: &Session) -> Option<&'a WorkingSet> {
    live.work(&session.binding.as_ref()?.root)
}

/// A comment as it is where the session works.
#[derive(Clone, Copy)]
struct Stands {
    lines: Option<Lines>,
    changing: bool,
    earlier: bool,
    /// 0 for lines the session changes, 1 for its file, then each directory
    /// farther up.
    distance: usize,
}

impl Comments {
    /// What to ask the service for this session: the comments on its paths,
    /// telling it what the session heard since. One without paths still asks,
    /// for its own comments that others dispute.
    pub fn ask(live: &Live, session: &Session) -> Operation {
        Operation::Near {
            paths: work(live, session)
                .into_iter()
                .flat_map(paths)
                .cloned()
                .collect(),
            heard: session.comments.clone(),
        }
    }

    /// Take the service's answer. One that failed leaves what was known.
    pub fn answered(
        &mut self,
        id: &SessionId,
        session: &mut Session,
        asked: Operation,
        answer: Result<Vec<Comment>, &'static str>,
    ) {
        let Operation::Near { paths, heard } = asked else {
            return;
        };
        match answer {
            Ok(comments) => {
                session.comments.retain(|h| !heard.contains(h));
                self.near.insert(id.clone(), Near { paths, comments });
            }
            // Asked again once the paths change or the service has news.
            Err(_) => {
                let near = self.near.entry(id.clone()).or_insert_with(|| Near {
                    paths: vec![],
                    comments: vec![],
                });
                near.paths = paths;
            }
        }
    }

    /// Have the listeners look again whose worktree now touches other paths,
    /// or lines a comment is about.
    pub fn moved(&mut self, live: &Live, state: &State, peers: &mut [Peer]) {
        self.near.retain(|id, _| state.sessions.contains_key(id));
        for sub in peers.iter_mut().filter_map(|p| p.subscription.as_mut()) {
            let Some(session) = state.sessions.get(&sub.id) else {
                continue;
            };
            let Some(root) = session.binding.as_ref().map(|b| &b.root) else {
                continue;
            };
            if sub.invalidated || !live.changed(root) {
                continue;
            }
            let Some(work) = live.work(root) else {
                continue;
            };
            let asked = self.near.get(&sub.id).map(|near| near.paths.as_slice());
            sub.invalidated = !asked.unwrap_or_default().iter().eq(paths(work))
                || self.news(&sub.id, live, session, false).wakes;
        }
    }

    /// What a listener is told. Desktop's hears of comments when it reads.
    pub fn told(&mut self, sub: &Subscription, live: &Live, session: &Session) -> News {
        if sub.action == Action::Codex {
            return News::default();
        }
        self.news(&sub.id, live, session, sub.action == Action::Read)
    }

    /// The comments this session has yet to hear, the closest first. A
    /// `read`, as before a push, also asks what became of those it heard.
    pub fn news(&mut self, id: &SessionId, live: &Live, session: &Session, read: bool) -> News {
        let (Some(root), Some(work)) = (
            session.binding.as_ref().map(|b| b.root.clone()),
            work(live, session),
        ) else {
            return News::default();
        };
        let Some(near) = self.near.get(id) else {
            return News::default();
        };
        let mut unheard = Vec::new();
        let (mut unjudged, mut unsettled) = (vec![], vec![]);
        let mut heard = Vec::new();
        for comment in &near.comments {
            let Some(stands) = stands(&mut self.places, &root, work, comment) else {
                continue;
            };
            let known = known(comment, &session.comments);
            let now = Heard {
                id: comment.id,
                version: comment.version,
                lines: stands.changing,
                asked: false,
            };
            let closer = stands.changing && comment.disputed.is_none();
            match known {
                None => unheard.push((stands, comment, now)),
                Some(k) if closer && !k.lines && !comment.own => {
                    unheard.push((stands, comment, now));
                }
                Some(k) if read && !k.asked && !comment.own => {
                    let mine = comment.mine;
                    let before = (unjudged.len(), unsettled.len());
                    if mine.is_none_or(|m| m.verdict.is_none()) {
                        unjudged.push(comment.id);
                    }
                    if stands.changing && mine.is_none_or(|m| !m.settled) {
                        unsettled.push(comment.id);
                    }
                    if before != (unjudged.len(), unsettled.len()) {
                        heard.push(Heard { asked: true, ..now });
                    }
                }
                Some(_) => {}
            }
        }
        unheard.sort_by_key(|(stands, c, _)| {
            (
                stands.distance,
                std::cmp::Reverse(c.helped),
                c.unneeded,
                c.id,
            )
        });
        let mut news = News::default();
        for (stands, comment, now) in unheard.iter().take(SHOWN) {
            news.wakes |= stands.changing && comment.disputed.is_none() && !comment.own;
            news.text.push_str(&output::said(&Said {
                comment,
                lines: stands.lines,
                changing: stands.changing,
                earlier: stands.earlier,
            }));
            heard.push(*now);
        }
        if unheard.len() > SHOWN {
            news.text
                .push_str(&output::more(unheard.len() - SHOWN, &id.0));
        }
        if !unjudged.is_empty() {
            news.text.push_str(&output::ask_feedback(&unjudged, &id.0));
        }
        if !unsettled.is_empty() {
            news.text.push_str(&output::ask_fate(&unsettled, &id.0));
        }
        news.heard = heard;
        news
    }
}

/// What the session heard of this version, by the service's word and by
/// what was printed since. None is nothing.
fn known(comment: &Comment, printed: &[Heard]) -> Option<Heard> {
    let told = comment.mine.map(|mine| Heard {
        id: comment.id,
        version: comment.version,
        lines: mine.lines,
        asked: mine.asked,
    });
    printed
        .iter()
        .filter(|h| h.id == comment.id && h.version == comment.version)
        .copied()
        .chain(told)
        .reduce(|a, b| Heard {
            lines: a.lines || b.lines,
            asked: a.asked || b.asked,
            ..a
        })
}

/// Where a comment is in this work, or None if it says nothing to it. Its
/// author hears only that it is disputed.
fn stands(
    places: &mut BTreeMap<Asked, Place>,
    root: &Path,
    work: &WorkingSet,
    comment: &Comment,
) -> Option<Stands> {
    if comment.own && comment.disputed.is_none() {
        return None;
    }
    let whole = |distance| Stands {
        lines: None,
        changing: false,
        earlier: false,
        distance,
    };
    if !comment.on_file() {
        let depth = |path: &str| path.matches('/').count();
        let on = if comment.path == substate_protocol::comments::ROOT {
            0
        } else {
            depth(&comment.path)
        };
        let near = paths(work)
            .filter(|path| comment.covers(path))
            .map(|path| 2 + depth(path) - on)
            .min();
        return near.or(comment.own.then_some(usize::MAX)).map(whole);
    }
    let Some(changed) = work.files.get(&comment.path) else {
        return comment.own.then(|| whole(usize::MAX));
    };
    let Some(anchor) = &comment.anchor else {
        return Some(whole(1));
    };
    let base = work.bases.get(&comment.path).unwrap_or(&work.base);
    let asked = (
        comment.path.clone(),
        anchor.commit.clone(),
        anchor.lines.start.get(),
        anchor.lines.end.get(),
        base.clone(),
    );
    if places.len() >= KEPT && !places.contains_key(&asked) {
        places.clear();
    }
    let place = *places
        .entry(asked)
        .or_insert_with(|| substate_observation::place(root, &comment.path, anchor, Some(base)));
    Some(match place {
        Place::Lines(lines) => {
            let meets = |own: &Lines| own.start <= lines.end && lines.start <= own.end;
            let changing = changed.iter().flatten().any(meets);
            Stands {
                lines: Some(lines),
                changing,
                earlier: false,
                distance: usize::from(!changing),
            }
        }
        Place::Changed => Stands {
            earlier: true,
            ..whole(1)
        },
        Place::Unknown => whole(1),
    })
}

/// Remember what was printed until the service knows, once for each version.
pub(super) fn printed(session: &mut Session, heard: Vec<Heard>) {
    for new in heard {
        match session
            .comments
            .iter_mut()
            .find(|h| (h.id, h.version) == (new.id, new.version))
        {
            Some(old) => {
                old.lines |= new.lines;
                old.asked |= new.asked;
            }
            None => session.comments.push(new),
        }
    }
}
