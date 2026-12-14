//! Synthetic paired replay using the client engine and the independent offline auditor.

pub mod coalescing;
mod scenario;
pub mod shrink;
mod simulation;

use std::{fmt, io};

use serde::Serialize;
use sha2::{Digest, Sha256};
use vt_core::Policy;

pub use scenario::{MAX_SCENARIO_BYTES, Scenario};
use simulation::Simulation;

#[derive(Debug)]
pub enum Error {
    ScenarioTooLarge,
    InvalidScenario,
    UnsupportedVersion,
    InvalidTiming,
    TickOverflow,
    WorkLimit,
    Engine(vt_core::TransitionError),
    Trace(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ScenarioTooLarge => f.write_str("scenario exceeds 16 KiB"),
            Self::InvalidScenario => f.write_str("invalid scenario TOML"),
            Self::UnsupportedVersion => f.write_str("unsupported scenario version"),
            Self::InvalidTiming => f.write_str("invalid scenario timing or acknowledgement order"),
            Self::TickOverflow => f.write_str("scenario tick overflow"),
            Self::WorkLimit => f.write_str("replay work limit exceeded"),
            Self::Engine(error) => write!(f, "replay engine error: {error}"),
            Self::Trace(error) => write!(f, "trace encoding error: {error}"),
        }
    }
}

impl std::error::Error for Error {}

fn add(tick: u64, delay: u64) -> Result<u64, Error> {
    tick.checked_add(delay).ok_or(Error::TickOverflow)
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Serialize)]
pub struct Timing {
    pub ready_us: Option<u64>,
    pub clear_receipt_us: Option<u64>,
    pub matching_ack_received_us: Option<u64>,
    pub qualifying_ack_us: Option<u64>,
    pub first_b_written_us: Option<u64>,
    pub timeout_us: Option<u64>,
}

#[derive(Serialize)]
pub struct Run {
    pub producer: &'static str,
    pub trace_sha256: String,
    pub timing: Timing,
    pub audit: vt_audit::Report,
    #[serde(skip)]
    pub trace: Vec<u8>,
}

#[derive(Serialize)]
pub struct Comparison {
    pub version: u32,
    pub scenario_sha256: String,
    pub seed: u64,
    pub interrupt_at_us: u64,
    pub eager: Run,
    pub gated: Run,
    pub added_wait_us: Option<u64>,
}

/// Replay the same explicit inputs with fresh client, peer, queue and recorder state.
pub fn replay(input: &[u8], seed: u64) -> Result<Comparison, Error> {
    let scenario = Scenario::parse(input)?;
    let eager = Simulation::run(&scenario, Policy::Eager)?;
    let gated = Simulation::run(&scenario, Policy::Gated)?;
    let added_wait_us = eager
        .timing
        .first_b_written_us
        .zip(gated.timing.first_b_written_us)
        .map(|(eager, gated)| gated.checked_sub(eager).ok_or(Error::InvalidTiming))
        .transpose()?;
    Ok(Comparison {
        version: 1,
        scenario_sha256: sha256(input),
        seed,
        interrupt_at_us: scenario.interrupt_at_us,
        eager,
        gated,
        added_wait_us,
    })
}
