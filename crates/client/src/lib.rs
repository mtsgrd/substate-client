//! Client-side wait formatting and a bounded local diagnostics sink.
pub mod behavior;
pub mod fixture;
pub mod output;
pub mod remote;
pub mod report;
pub mod verdict;
pub mod workflow;

use std::collections::VecDeque;
use std::io::Write;
use substate_protocol::{
    Advice,
    diagnostics::{Diagnostic, Event},
};

pub const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

pub use output::render;

/// Events for advice delivered in either the harness or a live daemon.
pub fn advice_events(advice: Advice) -> &'static [Event] {
    match advice {
        Advice::Continue => &[Event::Confirmed, Event::Precedence],
        Advice::Yield => &[Event::Confirmed, Event::Yield],
        Advice::Possible => &[Event::Possible],
        Advice::Note => &[Event::Note],
        Advice::Resume => &[Event::Cleared],
    }
}

#[derive(Default)]
pub struct Recorder(VecDeque<Diagnostic>);
impl Recorder {
    pub const LIMIT: usize = 1024;
    pub fn record(&mut self, value: Diagnostic) {
        if self.0.len() == Self::LIMIT {
            self.0.pop_front();
        }
        self.0.push_back(value);
    }
    pub fn export(&self, mut writer: impl Write) -> std::io::Result<()> {
        for event in &self.0 {
            serde_json::to_writer(&mut writer, event)?;
            writer.write_all(b"\n")?;
        }
        Ok(())
    }
}
