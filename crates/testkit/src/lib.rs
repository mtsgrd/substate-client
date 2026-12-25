//! What Substate's tests make the protocol's types with, each field a test
//! doesn't care about given its default here, once. For tests alone, as a dev
//! dependency. It knows the protocol and nothing that uses it: what plays a
//! scenario is kept beside the engine it plays.
//!
//! A test is its scenario, one action and what's asserted of it, in as close
//! to three lines as it goes. What most tests would repeat belongs here.
pub mod github;
pub mod keys;
pub mod queues;
mod work;

use std::ops::RangeInclusive;
use substate_protocol::{Lines, SessionId};
pub use work::{FILE, Work, editing, files, pushed, work};

/// A session's ID, by the name tests call it.
#[must_use]
pub fn id(name: &str) -> SessionId {
    SessionId(name.into())
}

/// A full commit ID, told apart by one hexadecimal digit.
#[must_use]
pub fn sha(digit: char) -> String {
    digit.to_string().repeat(40)
}

/// # Panics
/// On line zero, which no file has.
#[must_use]
pub fn lines(range: RangeInclusive<u32>) -> Lines {
    let line = |n: u32| n.try_into().expect("lines count from one");
    Lines {
        start: line(*range.start()),
        end: line(*range.end()),
    }
}

/// Which lines of a file changed: one range, several, or `Unknown`.
pub trait Spans {
    fn spans(self) -> Option<Vec<Lines>>;
}

/// The lines can't be told, as for a binary file.
#[derive(Clone, Copy)]
pub struct Unknown;

impl Spans for Unknown {
    fn spans(self) -> Option<Vec<Lines>> {
        None
    }
}

impl Spans for RangeInclusive<u32> {
    fn spans(self) -> Option<Vec<Lines>> {
        [self].spans()
    }
}

impl<const N: usize> Spans for [RangeInclusive<u32>; N] {
    fn spans(self) -> Option<Vec<Lines>> {
        Some(self.into_iter().map(lines).collect())
    }
}

impl Spans for Option<Vec<Lines>> {
    fn spans(self) -> Option<Vec<Lines>> {
        self
    }
}
