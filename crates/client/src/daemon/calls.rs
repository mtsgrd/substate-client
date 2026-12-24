//! A service outside this process answers on threads of its own, so no
//! session waits on another's call. A registration has one call out at a
//! time, which keeps its calls in the order they were made: a report
//! reaches the service before the End that follows it.
use super::Connection;
use crate::live;
use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::thread;
use substate_protocol::comments::{Comment, Operation as Near};
use substate_protocol::{Batch, Registration, Service, SessionId, keys::Record};

/// What the service answered, for the serving thread to act on.
pub(super) enum Answer {
    /// To a registration's own call.
    Binding(live::Answer),
    /// To a call for a peer, by the peer's number.
    Peer(u64, ForPeer),
}

pub(super) enum ForPeer {
    Batch(Woken),
    Records(Result<Vec<Record>, &'static str>),
}

pub(super) struct Woken {
    pub batch: Result<Option<Batch>, &'static str>,
    pub near: (Near, Result<Vec<Comment>, &'static str>),
    /// The news of failing tests the service now knows was heard.
    pub heard: Vec<u64>,
}

pub(super) struct Done {
    pub registration: SessionId,
    /// None after a call that panicked.
    pub answer: Option<Answer>,
}

pub(super) struct Calls {
    out: BTreeSet<SessionId>,
    sender: mpsc::Sender<Done>,
    answers: mpsc::Receiver<Done>,
    ready: UnixStream,
    notify: Arc<UnixStream>,
}

impl Calls {
    pub fn new() -> io::Result<Self> {
        let (ready, notify) = UnixStream::pair()?;
        ready.set_nonblocking(true)?;
        notify.set_nonblocking(true)?;
        let (sender, answers) = mpsc::channel();
        Ok(Self {
            out: BTreeSet::new(),
            sender,
            answers,
            ready,
            notify: Arc::new(notify),
        })
    }

    /// Written to, it ends the daemon's wait as an answer does.
    pub fn waker(&self) -> Arc<UnixStream> {
        Arc::clone(&self.notify)
    }

    /// Readable once an answer has arrived.
    pub fn socket(&self) -> &UnixStream {
        &self.ready
    }

    pub fn busy(&self, actor: &Registration) -> bool {
        self.out.contains(&actor.session)
    }

    pub fn any(&self) -> bool {
        !self.out.is_empty()
    }

    /// Makes `call` here and gives its result, for a service in this
    /// process. Otherwise makes it on a thread of its own and gives None:
    /// `answer` then turns the result into what arrives later.
    pub fn start<T>(
        &mut self,
        service: &mut impl Connection,
        actor: &Registration,
        call: impl FnOnce(&mut dyn Service, &Registration) -> T + Send + 'static,
        answer: impl FnOnce(T) -> Answer + Send + 'static,
    ) -> Option<T> {
        let Some(mut worker) = service.worker() else {
            return Some(call(service, actor));
        };
        // Start the thread before handing it the call, which stays here
        // when the system has no thread to spare.
        let (job, work) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let started = thread::Builder::new()
            .name("substate-call".into())
            .spawn(move || work.recv().map(|job| job()));
        if started.is_err() {
            return Some(call(service, actor));
        }
        let (sender, notify) = (self.sender.clone(), Arc::clone(&self.notify));
        let actor = actor.clone();
        self.out.insert(actor.session.clone());
        let job = job.send(Box::new(move || {
            // A call that panics still frees its registration.
            let answer = catch_unwind(AssertUnwindSafe(|| answer(call(&mut *worker, &actor))));
            let done = Done {
                registration: actor.session,
                answer: answer.ok(),
            };
            // A daemon that has stopped takes no answers, and a full socket
            // already holds a wake.
            if sender.send(done).is_ok() {
                let _ = (&*notify).write(&[1]);
            }
        }));
        job.expect("a started thread waits for its call");
        None
    }

    /// The answers that have arrived, each freeing its registration for
    /// the next call.
    pub fn finished(&mut self) -> Vec<Done> {
        let mut wakes = [0; 64];
        while (&self.ready).read(&mut wakes).is_ok_and(|n| n > 0) {}
        let done: Vec<_> = self.answers.try_iter().collect();
        for answer in &done {
            self.out.remove(&answer.registration);
        }
        done
    }
}

/// The service and its calls out, as `Live` calls through them.
pub(super) struct Asker<'a, S> {
    pub service: &'a mut S,
    pub calls: &'a mut Calls,
}

impl<S: Connection> live::Ask for Asker<'_, S> {
    fn busy(&self, actor: &Registration) -> bool {
        self.calls.busy(actor)
    }

    fn ask<T>(
        &mut self,
        actor: &Registration,
        call: impl FnOnce(&mut dyn Service, &Registration) -> T + Send + 'static,
        answer: impl FnOnce(T) -> live::Answer + Clone + Send + 'static,
    ) -> Option<live::Answer> {
        let here = answer.clone();
        let later = move |result| Answer::Binding(answer(result));
        self.calls.start(self.service, actor, call, later).map(here)
    }
}
