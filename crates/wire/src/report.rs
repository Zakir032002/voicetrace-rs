use std::collections::BTreeMap;

use serde::Serialize;
use vt_core::Tick;

use crate::protocol::ProtocolError;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed,
    Disconnected,
    InvalidInput,
    SocketReadFailed,
    StartTimeout,
    SessionTimeout,
    FrameLimit,
    ClearWriteFailed,
    ClearTimeout,
    AudioWriteFailed,
    MarkerWriteFailed,
    MarkerTimeout,
    StopWriteFailed,
    ShutdownTimeout,
    CloseHandshakeFailed,
    CoreError,
}

impl From<Outcome> for vt_trace::Outcome {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Completed => Self::Completed,
            Outcome::Disconnected => Self::Disconnected,
            Outcome::InvalidInput => Self::InvalidInput,
            Outcome::SocketReadFailed => Self::SocketReadFailed,
            Outcome::StartTimeout => Self::StartTimeout,
            Outcome::SessionTimeout => Self::SessionTimeout,
            Outcome::FrameLimit => Self::FrameLimit,
            Outcome::ClearWriteFailed => Self::ClearWriteFailed,
            Outcome::ClearTimeout => Self::ClearTimeout,
            Outcome::AudioWriteFailed => Self::AudioWriteFailed,
            Outcome::MarkerWriteFailed => Self::MarkerWriteFailed,
            Outcome::MarkerTimeout => Self::MarkerTimeout,
            Outcome::StopWriteFailed => Self::StopWriteFailed,
            Outcome::ShutdownTimeout => Self::ShutdownTimeout,
            Outcome::CloseHandshakeFailed => Self::CloseHandshakeFailed,
            Outcome::CoreError => Self::CoreError,
        }
    }
}

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Observation {
    A1Written,
    A1Played,
    Interrupt,
    ClearWritten,
    ReadyB,
    ClearAck,
    StartB,
    FirstBWritten,
    B1Written,
    B1Played,
    StopWritten,
    PeerClosed,
    ClearTimeout,
}

/// Allowlisted counters and local observations. This type retains no wire data.
#[derive(Serialize)]
pub struct Summary {
    pub outcome: Outcome,
    pub generation: u64,
    policy: &'static str,
    pub(crate) media_rx: u64,
    pub(crate) a_frames: u64,
    pub(crate) b_frames: u64,
    pub(crate) b_starts: u64,
    pub(crate) clear_writes: u64,
    pub(crate) timeouts: u64,
    pub(crate) a1_seen_before_interrupt: bool,
    pub(crate) engine_end: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) protocol_error: Option<ProtocolError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ready_b_planned_us: Option<u64>,
    order: BTreeMap<Observation, u64>,
    observed_us: BTreeMap<Observation, u64>,
}

impl Summary {
    pub(crate) fn new(generation: u64) -> Self {
        Self {
            outcome: Outcome::Disconnected,
            generation,
            policy: "gated",
            media_rx: 0,
            a_frames: 0,
            b_frames: 0,
            b_starts: 0,
            clear_writes: 0,
            timeouts: 0,
            a1_seen_before_interrupt: false,
            engine_end: None,
            protocol_error: None,
            ready_b_planned_us: None,
            order: BTreeMap::new(),
            observed_us: BTreeMap::new(),
        }
    }

    pub(crate) fn observe(&mut self, event: Observation, at: Tick) {
        let index = self.order.len() as u64 + 1;
        let old = self.order.insert(event, index);
        debug_assert!(old.is_none());
        self.observed_us.insert(event, at.0);
    }

    pub(crate) fn invalid(&mut self, error: ProtocolError) -> Outcome {
        self.protocol_error = Some(error);
        Outcome::InvalidInput
    }
}
