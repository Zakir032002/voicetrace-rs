//! Metadata-only observations of an external WebSocket application.
//! This ledger is separate from the v1 trace format for instrumented clients.

use serde::Serialize;

pub const MAX_OBSERVATIONS: usize = 1_024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Point {
    pub seq: u64,
    pub us: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    A,
    B,
    C,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    MissingStreamId,
    WrongStreamId,
    InvalidMessage,
    InvalidAudio,
    InvalidMarker,
}

impl Problem {
    pub const fn code(self) -> &'static str {
        match self {
            Self::MissingStreamId => "missing_stream_id",
            Self::WrongStreamId => "wrong_stream_id",
            Self::InvalidMessage => "invalid_message",
            Self::InvalidAudio => "invalid_audio",
            Self::InvalidMarker => "invalid_marker",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    StartSent,
    MediaTrigger,
    AudioRx { turn: Turn, bytes: usize },
    CheckpointRx { marker: u32, earliest_send_us: u64 },
    MarkerCancelled { marker: u32 },
    MarkerSent { marker: u32 },
    ClearRx,
    AdditionalClearRx,
    AckBegin,
    AckDone,
    AckFailed,
    ProtocolError { problem: Problem },
    ApplicationStop,
    PeerClosed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Observation {
    #[serde(flatten)]
    pub at: Point,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    WindowComplete,
    StartupTimeout,
    SessionTimeout,
    ConnectFailed,
    HandshakeFailed,
    Disconnected,
    ReadFailed,
    WriteFailed,
    CloseFailed,
    Limit,
    ApplicationStop,
}

pub struct Evidence {
    rows: Vec<Observation>,
    dropped: u64,
    pub fixture: bool,
    pub end: End,
}

impl Evidence {
    pub fn new(fixture: bool) -> Self {
        Self {
            rows: Vec::new(),
            dropped: 0,
            fixture,
            end: End::ConnectFailed,
        }
    }

    pub fn observe(&mut self, us: u64, event: Event) {
        if self.rows.len() == MAX_OBSERVATIONS {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        let seq = self.rows.len() as u64 + 1;
        self.rows.push(Observation {
            at: Point { seq, us },
            event,
        });
    }

    pub fn rows(&self) -> &[Observation] {
        &self.rows
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}
