//! A term belongs to one request. Waiting never spends it and renewal never
//! moves the start of continuous occupancy.
use super::{Context, SessionId};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use substate_protocol::keys::{DEFAULT_TERM, MAX_OCCUPANCY};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Request {
    id: SessionId,
    term: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Hold {
    request: Request,
    since: u64,
    renewed: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Lease {
    pub slots: u32,
    // A lease persisted before explicit creation may only drain its existing queue.
    #[serde(default)]
    pub resource_created: bool,
    #[serde(default)]
    pub detail: Option<String>,
    holds: Vec<Hold>,
    waiting: VecDeque<Request>,
}

impl Hold {
    fn live(&self, now: u64) -> bool {
        now.saturating_sub(self.renewed) < self.request.term
    }
}

impl Lease {
    pub fn create(
        prior: Option<&Self>,
        slots: Option<u32>,
        detail: Option<String>,
        ctx: &Context<'_>,
    ) -> Result<Self, &'static str> {
        if let Some(old) = prior {
            if old.resource_created {
                return Err("resource already exists");
            }
            // Check expiry and pending grants without changing state on rejection.
            let mut live = old.clone();
            live.reconcile(ctx, None);
            if !live.holds.is_empty() || !live.waiting.is_empty() {
                return Err("lease busy");
            }
        }
        Ok(Self {
            slots: slots.unwrap_or(1),
            resource_created: true,
            detail,
            holds: Vec::new(),
            waiting: VecDeque::new(),
        })
    }

    pub fn holders(&self) -> impl Iterator<Item = &SessionId> {
        self.holds.iter().map(|hold| &hold.request.id)
    }

    /// Whether this holder kept renewing within its own term.
    pub fn live(&self, id: &SessionId, now: u64) -> bool {
        self.holds
            .iter()
            .any(|hold| &hold.request.id == id && hold.live(now))
    }

    pub fn queue(&self) -> impl Iterator<Item = &SessionId> {
        self.waiting.iter().map(|request| &request.id)
    }

    pub fn status(&self) -> &'static str {
        if self.holds.is_empty() {
            "free"
        } else {
            "held"
        }
    }

    // The daemon schedules renewal from this field. Each participant must
    // see its own term, even before its request reaches the front.
    pub fn term(&self, actor: Option<&SessionId>) -> u64 {
        self.holds
            .iter()
            .map(|h| &h.request)
            .chain(&self.waiting)
            .find(|r| Some(&r.id) == actor)
            .or_else(|| self.holds.first().map(|h| &h.request))
            .map_or(DEFAULT_TERM, |r| r.term)
    }

    pub fn contains(&self, actor: &SessionId) -> bool {
        self.holders().chain(self.queue()).any(|id| id == actor)
    }

    pub fn take(
        &mut self,
        actor: &SessionId,
        wait: bool,
        term: Option<u64>,
        slots: Option<u32>,
        now: u64,
    ) -> Result<(), &'static str> {
        if slots.is_some_and(|slots| slots != self.slots) {
            return Err("lease capacity already set");
        }
        if self.holders().any(|id| id == actor) {
            return Ok(());
        }
        if !wait && self.holds.len() == self.slots as usize {
            return Err("lease busy");
        }
        if !self.queue().any(|id| id == actor) {
            self.waiting.push_back(Request {
                id: actor.clone(),
                term: term.unwrap_or(DEFAULT_TERM),
            });
            self.grant(now);
        }
        Ok(())
    }

    pub fn release(&mut self, actor: &SessionId, ctx: &Context<'_>) -> Result<(), &'static str> {
        if !self.queue().any(|id| id == actor)
            && !self
                .holds
                .iter()
                .any(|h| &h.request.id == actor && h.live(ctx.now))
        {
            return Err("not a holder or waiter");
        }
        // Cancel before granting. A departing waiter cannot displace
        // another holder just as that holder hits the contention limit.
        self.reconcile(ctx, Some(actor));
        Ok(())
    }

    pub fn renew(&mut self, actor: &SessionId, now: u64) -> bool {
        let Some(hold) = self.holds.iter_mut().find(|h| &h.request.id == actor) else {
            return false;
        };
        hold.renewed = hold.renewed.max(now);
        true
    }

    pub fn reconcile(&mut self, ctx: &Context<'_>, departing: Option<&SessionId>) {
        let eligible = |id: &SessionId| Some(id) != departing && ctx.active.contains_key(id);
        self.waiting.retain(|request| eligible(&request.id));
        self.holds
            .retain(|hold| eligible(&hold.request.id) && hold.live(ctx.now));
        self.grant(ctx.now);
    }

    fn grant(&mut self, now: u64) {
        // Fill vacancies first. When several holders hit the cap at once,
        // displace only as many as still have someone waiting for a slot.
        let mut needed =
            (self.holds.len() + self.waiting.len()).saturating_sub(self.slots as usize);
        self.holds.retain(|hold| {
            if needed > 0 && now.saturating_sub(hold.since) >= MAX_OCCUPANCY {
                needed -= 1;
                return false;
            }
            true
        });
        while self.holds.len() < self.slots as usize {
            let Some(request) = self.waiting.pop_front() else {
                break;
            };
            self.holds.push(Hold {
                request,
                since: now,
                renewed: now,
            });
        }
    }
}
