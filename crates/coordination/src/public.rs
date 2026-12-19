//! One board per verified upstream. The service supplies a complete snapshot
//! of current consents and verified public paths. No private session or
//! repository metadata is needed here.
use crate::ranges::Ranges;
use std::collections::{BTreeMap, BTreeSet, hash_map::RandomState};
use std::hash::BuildHasher;
use substate_protocol::{
    Lines, PersonId,
    public::{Files, Order, Overlap, PRECEDENCE_SECONDS},
};

// Keep both live work and churn history bounded. At capacity, omit new work
// instead of evicting an existing cooldown to make room for a fresh identity.
const MAX_MEMBERS: usize = 256;
const MAX_PEOPLE: usize = 1024;
const MAX_EDGES: usize = 2048;
const MAX_MATCHES: usize = 128;

#[derive(Clone)]
pub struct Member {
    pub id: String,
    pub person: PersonId,
    pub label: Option<String>,
    pub base: String,
    pub files: Files,
    pub expires_at: u64,
}

struct Active {
    person: PersonId,
    label: Option<String>,
    base: String,
    files: BTreeMap<String, Option<Ranges>>,
    expires_at: u64,
    joined: u64,
}

/// After two minutes of precedence and two minutes of cooldown, only
/// newly covered lines can open a fresh window. Continuously reported
/// lines retain their old sequence, so they cannot win another window.
#[derive(Default, Clone, Copy)]
struct Window {
    first_sequence: u64,
    until: u64,
}

impl Window {
    fn available(self, now: u64) -> bool {
        self.first_sequence == 0 || now >= self.until.saturating_add(PRECEDENCE_SECONDS)
    }

    fn rank(self, now: u64, since: u64) -> Option<u64> {
        (now < self.until && since >= self.first_sequence).then_some(since)
    }
}

#[derive(Default)]
pub struct Board {
    active: BTreeMap<String, Active>,
    // Each person has one window across all their consents. Retain the
    // deadline for one more window even if the person disappears.
    windows: BTreeMap<PersonId, Window>,
    muted: BTreeSet<(PersonId, PersonId)>,
    keys: [RandomState; 2],
    sequence: u64,
    clock: u64,
}

impl Board {
    /// Replace all prior work. Reports observed in one sync have equal rank,
    /// even if the server changes their order between queries.
    pub fn sync(&mut self, now: u64, members: Vec<Member>) {
        self.clock = self.clock.max(now);
        let now = self.clock;
        self.sequence = self.sequence.saturating_add(1);
        let previous = std::mem::take(&mut self.active);
        let mut last_consent = BTreeMap::<&PersonId, u64>::new();
        for old in previous.values() {
            let end = last_consent.entry(&old.person).or_default();
            *end = (*end).max(old.expires_at.min(now));
        }
        let prior = |m: &Member| {
            previous
                .get(&m.id)
                .filter(|old| old.person == m.person && old.expires_at > now)
        };
        let members: Vec<_> = members
            .into_iter()
            .filter(|m| m.expires_at > now)
            .take(MAX_MEMBERS)
            .collect();
        let continuing: BTreeSet<_> = members
            .iter()
            .filter_map(|m| prior(m).map(|old| &old.person))
            .collect();

        self.windows.retain(|person, window| {
            if continuing.contains(person) {
                return true;
            }
            // Retiring the last consent begins a new cooldown, even if
            // precedence had already ended. Do this once per departure.
            if let Some(&end) = last_consent.get(person) {
                window.first_sequence = self.sequence;
                window.until = end;
            }
            !window.available(now)
        });
        for member in members {
            if self.windows.len() == MAX_PEOPLE && !self.windows.contains_key(&member.person) {
                continue;
            }
            let old = prior(&member);
            let id = member.id.clone();
            let active = Active::new(member, old, self.sequence);
            let window = self.windows.entry(active.person.clone()).or_default();
            if window.available(now)
                && active
                    .files
                    .values()
                    .flatten()
                    .any(|r| r.added_at(self.sequence))
            {
                window.first_sequence = self.sequence;
                window.until = now.saturating_add(PRECEDENCE_SECONDS);
            }
            self.active.insert(id, active);
        }
        // Consent IDs rotate. Mutes span all sessions and survive a quick
        // rejoin, but retain no unbounded directory of departed people.
        self.muted
            .retain(|(a, b)| self.windows.contains_key(a) && self.windows.contains_key(b));
    }

    pub fn matches(&self, now: u64, id: &str) -> Vec<Overlap> {
        self.visible(now, id)
            .into_iter()
            .map(|(_, item)| item)
            .collect()
    }

    /// The service may use the returned identity for a private abuse report.
    /// Resolve only a currently visible handle, then hide both sides.
    pub fn mute(&mut self, now: u64, id: &str, handle: &str) -> Option<PersonId> {
        let person = self
            .visible(now, id)
            .into_iter()
            .find(|(_, item)| item.handle == handle)?
            .0
            .clone();
        let viewer = &self.active.get(id)?.person;
        self.muted.insert(pair(viewer, &person));
        Some(person)
    }

    fn visible(&self, now: u64, id: &str) -> Vec<(&PersonId, Overlap)> {
        let now = now.max(self.clock);
        let mut result = Vec::new();
        let Some(viewer) = self.active.get(id).filter(|m| m.expires_at > now) else {
            return result;
        };
        for (peer_id, peer) in &self.active {
            if peer.expires_at <= now
                || peer.person == viewer.person
                || self.muted.contains(&pair(&viewer.person, &peer.person))
            {
                continue;
            }
            // Scope opaque handles to this board, recipient and both live
            // consents. No reverse directory or stable public person ID.
            let scope = (id, viewer.joined, peer_id, peer.joined);
            let handle = format!(
                "{:016x}{:016x}",
                self.keys[0].hash_one(scope),
                self.keys[1].hash_one(scope)
            );
            let windows = (self.windows[&viewer.person], self.windows[&peer.person]);
            viewer.compare(peer, now, windows, &handle, &mut result);
            if result.len() >= MAX_MATCHES {
                break;
            }
        }
        result
    }
}

fn pair(a: &PersonId, b: &PersonId) -> (PersonId, PersonId) {
    (a.min(b).clone(), a.max(b).clone())
}

impl Active {
    fn new(member: Member, previous: Option<&Self>, sequence: u64) -> Self {
        let prior = previous.filter(|old| old.base == member.base);
        let mut files = BTreeMap::new();
        let mut remaining = MAX_EDGES;
        for (path, lines) in member.files.into_iter().take(MAX_EDGES) {
            let ranges = match lines {
                Some(lines) if !member.base.is_empty() => {
                    let before = prior.and_then(|m| m.files.get(&path)?.as_ref());
                    let runs = Ranges::new(lines, before, sequence);
                    // Repeated expansion can introduce many different ages
                    // even when the latest snapshot contains just one span.
                    let Some(left) = remaining.checked_sub(runs.boundary_count()) else {
                        continue;
                    };
                    remaining = left;
                    Some(runs)
                }
                _ => None,
            };
            files.insert(path, ranges);
        }
        Self {
            person: member.person,
            label: member.label,
            base: member.base,
            files,
            expires_at: member.expires_at,
            joined: previous.map_or(sequence, |m| m.joined),
        }
    }

    fn compare<'a>(
        &self,
        peer: &'a Self,
        now: u64,
        (mine_window, peer_window): (Window, Window),
        handle: &str,
        result: &mut Vec<(&'a PersonId, Overlap)>,
    ) {
        let expires = self
            .expires_at
            .min(peer.expires_at)
            .min(now.saturating_add(PRECEDENCE_SECONDS));
        for (path, mine) in &self.files {
            let Some(theirs) = peer.files.get(path) else {
                continue;
            };
            let mut emit = |lines: Option<Lines>, order: Order| {
                let until = match order {
                    Order::YouFirst => mine_window.until,
                    Order::OtherFirst => peer_window.until,
                    Order::Uncertain => expires,
                };
                if let Some((_, last)) = result.last_mut()
                    && last.handle == handle
                    && last.path == *path
                    && last.order == order
                    && let (Some(prior), Some(next)) = (&mut last.lines, lines)
                    && prior.end.checked_add(1) == Some(next.start)
                {
                    prior.end = next.end;
                    return false;
                }
                result.push((
                    &peer.person,
                    Overlap {
                        handle: handle.into(),
                        label: peer.label.clone(),
                        path: path.clone(),
                        lines,
                        order,
                        expires_in: expires.min(until) - now,
                    },
                ));
                result.len() >= MAX_MATCHES
            };
            if let (Some(a), Some(b)) = (mine, theirs)
                && self.base == peer.base
            {
                for lines in Ranges::segments([a, b].into_iter()) {
                    if let (Some(left), Some(right)) = (a.first(lines.start), b.first(lines.start))
                    {
                        let order =
                            precedence(mine_window.rank(now, left), peer_window.rank(now, right));
                        if emit(Some(lines), order) {
                            return;
                        }
                    }
                }
            } else if emit(None, Order::Uncertain) {
                return;
            }
        }
    }
}

fn precedence(mine: Option<u64>, theirs: Option<u64>) -> Order {
    match (mine, theirs) {
        (Some(_), None) => Order::YouFirst,
        (None, Some(_)) => Order::OtherFirst,
        (Some(a), Some(b)) if a < b => Order::YouFirst,
        (Some(a), Some(b)) if a > b => Order::OtherFirst,
        _ => Order::Uncertain,
    }
}

#[cfg(test)]
mod tests;
