//! Local-only events. No free-text payloads, user identifiers or paths.
//! The run assigns numeric handles to sessions, reports and events.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Fixture,
    HostedSmoke,
    Hosted,
    ZircAssisted,
    SubstateOnly,
}

impl Mode {
    /// The label an operator or a check sets in SUBSTATE_MODE. Anything
    /// unrecognised counts as ordinary development.
    pub fn named(value: Option<&str>) -> Self {
        match value {
            Some("hosted") => Self::Hosted,
            Some("fixture") => Self::Fixture,
            Some("hosted_smoke") => Self::HostedSmoke,
            Some("zirc_assisted") => Self::ZircAssisted,
            _ => Self::SubstateOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Start,
    Away,
    Active,
    End,
    WatchStart,
    WatchStop,
    Changed,
    Dropped,
    Gap,
    Rescan,
    Confirmed,
    Possible,
    Precedence,
    Yield,
    Cleared,
    EditedAgain,
    Moved,
    Resumed,
    Unknown,
    Expected,
    Note,
    Silent,
    Queued,
    Received,
    Printed,
    Acknowledged,
    Replay,
    Missed,
    DaemonStart,
    IdleExit,
    Crash,
    Restart,
    Disconnected,
    Reconnected,
    Recovered,
    /// Which command carried an acknowledged batch to the CLI's output.
    ReadDirect,
    ReadWait,
    /// The CLI took a batch and never confirmed printing it.
    OutputFailed,
    /// A tool's reminder, as reported by its adapter.
    QueueFailed,
    Coalesced,
    Consumed,
    Dismissed,
    /// What followed a printed yield or clearance, on the signal's handle.
    Superseded,
    YieldCleared,
    /// The recipient's own side of a printed overlap, as it was then.
    OwnCommitted,
    OwnDirty,
    OwnUnresolved,
    // Reservations are gone. These five stay so that older records read.
    LeaseQueued,
    LeaseGranted,
    LeaseRefused,
    LeaseCancelled,
    LeaseLost,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub mode: Mode,
    pub elapsed_ms: u64,
    pub session: u64,
    pub correlation: u64,
    pub position: u64,
    pub event: Event,
}

impl Diagnostic {
    /// Correlations from here up are handles for one signal or one lease
    /// request. Below it, a row is correlated only by its stream position,
    /// which several signals can share. A daemon that assigns handles marks
    /// its start row with this value.
    pub const HANDLES: u64 = 1 << 32;
}

// Fixed sets keep the service's numbers bounded however long it runs.
macro_rules! fixed {
    ($(#[$doc:meta])* $name:ident { $($(#[$note:meta])* $item:ident),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($(#[$note])* $item),+ }
        impl $name {
            pub const ALL: &[Self] = &[$(Self::$item),+];
        }
    };
}

fixed!(
    /// Totals kept by the service since it started.
    Counter {
        /// A pair of sessions met on a path. Why it did or did not warn.
        SharedHistory,
        SharedCherryPick,
        IndependentCommits,
        Unattributed,
        Incomparable,
        /// A report gave one recipient something to act on.
        Decision,
        SessionExpired,
        // Reservations are gone. These five stay so that older totals read.
        LeaseGranted,
        LeaseReleased,
        LeaseExpired,
        LeaseDisplaced,
        LeaseInactive,
        StaleWrite,
        WebhookAccepted,
        WebhookReplayed,
        WebhookIgnored,
        WebhookRejected,
        WebhookFailed,
        DashboardOpened,
        DashboardRefreshed,
        DashboardCoalesced,
        DashboardLost,
        SignedIn,
        PairStarted,
        PairApproved,
        PairGranted,
        /// A paired registration's first stream after an accepted report.
        PairedSessionConnected,
        /// Distinct registrations on open machine streams at snapshot time.
        /// This is a gauge. Never add it across snapshots.
        ConnectedSessions,
        DeviceRevoked,
        WorkspaceDeleted,
        AccountRejected,
        AccountFailed,
        RequestOk,
        RequestRejected,
        RequestFailed,
    }
);

fixed!(
    /// Handling time inside the service, without the network.
    Timing {
        Request,
        Webhook,
        DashboardView,
    }
);

/// Upper bounds in milliseconds. One more bucket holds anything slower.
pub const BUCKETS: [u64; 12] = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000];

/// The service's whole diagnostic state. Replaced in place, never appended.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Totals {
    pub mode: Mode,
    pub started_ms: u64,
    pub elapsed_ms: u64,
    pub counters: BTreeMap<Counter, u64>,
    pub timings: BTreeMap<Timing, Vec<u64>>,
}
