use serde::Deserialize;
use vt_core::CLEAR_DEADLINE_US;

use crate::{Error, add};

pub const MAX_SCENARIO_BYTES: usize = 16 * 1024;
pub(super) const B_PLAYBACK_US: u64 = 400_000;
pub(super) const A_PLAYBACK_US: u64 = 800_000;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Clock {
    VirtualUs,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Marker {
    CancelOnClear,
}

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadyOrder {
    #[default]
    ReadyFirst,
    AckFirst,
}

/// External stimuli only. Clear receipts and acknowledgements are created by the peer.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    version: u32,
    #[serde(rename = "clock")]
    _clock: Clock,
    clear_deadline_us: u64,
    #[serde(rename = "pending_a_marker")]
    _pending_a_marker: Marker,
    pub(super) interrupt_at_us: u64,
    pub(super) ready_after_interrupt_us: u64,
    pub(super) clear_ack_after_write_us: Option<u64>,
    pub(super) stop_at_us: u64,
    #[serde(default)]
    pub(super) clear_write_delay_us: u64,
    #[serde(default)]
    pub(super) fail_clear_write: bool,
    pub(super) wrong_stream_ack_after_write_us: Option<u64>,
    pub(super) duplicate_ack_after_write_us: Option<u64>,
    pub(super) stale_a1_after_interrupt_us: Option<u64>,
    pub(super) close_after_interrupt_us: Option<u64>,
    #[serde(default)]
    pub(super) ready_order: ReadyOrder,
}

impl Scenario {
    pub fn parse(input: &[u8]) -> Result<Self, Error> {
        if input.len() > MAX_SCENARIO_BYTES {
            return Err(Error::ScenarioTooLarge);
        }
        let text = std::str::from_utf8(input).map_err(|_| Error::InvalidScenario)?;
        let scenario: Self = toml::from_str(text).map_err(|_| Error::InvalidScenario)?;
        scenario.validate()?;
        Ok(scenario)
    }

    fn validate(&self) -> Result<(), Error> {
        if self.version != 1 {
            return Err(Error::UnsupportedVersion);
        }
        if self.clear_deadline_us != CLEAR_DEADLINE_US
            || self.interrupt_at_us >= self.stop_at_us
            || add(self.interrupt_at_us, self.ready_after_interrupt_us)? > self.stop_at_us
            || self.duplicate_ack_after_write_us.is_some_and(|duplicate| {
                self.clear_ack_after_write_us
                    .is_none_or(|first| duplicate < first)
            })
        {
            return Err(Error::InvalidTiming);
        }
        let clear_receipt = add(self.interrupt_at_us, self.clear_write_delay_us)?;
        add(clear_receipt, CLEAR_DEADLINE_US)?;
        for offset in [
            self.clear_ack_after_write_us,
            self.wrong_stream_ack_after_write_us,
            self.duplicate_ack_after_write_us,
        ]
        .into_iter()
        .flatten()
        {
            add(clear_receipt, offset)?;
        }
        for offset in [
            self.stale_a1_after_interrupt_us,
            self.close_after_interrupt_us,
        ]
        .into_iter()
        .flatten()
        {
            add(self.interrupt_at_us, offset)?;
        }
        // A successful first frame can occur at any observed tick through the horizon.
        add(self.stop_at_us, B_PLAYBACK_US)?;
        Ok(())
    }
}
