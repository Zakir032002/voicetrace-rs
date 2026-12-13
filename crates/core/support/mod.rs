//! Shared synthetic driver for integration tests and the example.

pub mod observer;

use observer::{Verdict, inspect};
use serde::Deserialize;
use vt_core::{
    CLEAR_DEADLINE_US, Connection, Effect, Engine, Event, Generation, Input, Output, Policy,
    StreamId, Tick, TransitionError, Turn,
};

pub const CONNECTION: Connection = Connection {
    generation: Generation(1),
    stream: StreamId(42),
};
pub const FAST: &str = include_str!("../../../fixtures/fast.toml");
pub const DELAYED: &str = include_str!("../../../fixtures/delayed.toml");
pub const MISSING: &str = include_str!("../../../fixtures/missing.toml");
pub const POLICIES: [Policy; 2] = [Policy::Eager, Policy::Gated];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Observation {
    Input(Input),
    Effect(Output),
    BWritten(Tick),
}

pub struct Driver {
    engine: Engine,
    pub observations: Vec<Observation>,
}

impl Driver {
    pub fn new(policy: Policy) -> Self {
        Self {
            engine: Engine::new(policy, CONNECTION, Tick(0)),
            observations: Vec::new(),
        }
    }

    pub fn feed(&mut self, at: u64, event: Event) -> Result<Vec<Output>, TransitionError> {
        let input = Input {
            at: Tick(at),
            event,
        };
        let outputs = self.engine.step(input)?;
        self.observations.push(Observation::Input(input));
        for &output in &outputs {
            self.observations.push(Observation::Effect(output));
            if output.effect == Effect::StartB {
                self.observations.push(Observation::BWritten(output.at));
            }
        }
        Ok(outputs)
    }

    pub fn first_b(&self) -> Option<Tick> {
        self.observations.iter().find_map(|entry| match entry {
            Observation::BWritten(at) => Some(*at),
            _ => None,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    version: u32,
    clock: String,
    clear_deadline_us: u64,
    pub interrupt_at_us: u64,
    ready_after_interrupt_us: u64,
    clear_ack_after_write_us: Option<u64>,
    pending_a_marker: String,
    stop_at_us: u64,
}

impl Fixture {
    pub fn parse(text: &str) -> Result<Self, String> {
        let fixture: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        if fixture.version != 1
            || fixture.clock != "virtual_us"
            || fixture.clear_deadline_us != CLEAR_DEADLINE_US
            || fixture.pending_a_marker != "cancel_on_clear"
        {
            return Err("expected the version 1 virtual_us clear contract".into());
        }
        fixture.schedule().ticks()?;
        Ok(fixture)
    }

    pub fn schedule(&self) -> Schedule {
        Schedule {
            interrupt: self.interrupt_at_us,
            ready_after_interrupt: self.ready_after_interrupt_us,
            ack_after_write: self.clear_ack_after_write_us,
            stop: self.stop_at_us,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Schedule {
    pub interrupt: u64,
    pub ready_after_interrupt: u64,
    pub ack_after_write: Option<u64>,
    pub stop: u64,
}

impl Schedule {
    pub fn observe(self, policy: Policy) -> Result<Row, String> {
        let driver = self.run(policy)?;
        let checks = inspect(policy, &driver.observations);
        let verdict = checks.verdict().map_err(|err| {
            format!(
                "{policy:?}, ready +{}, ack {:?}: {err}",
                self.ready_after_interrupt, self.ack_after_write,
            )
        })?;
        Ok(Row {
            policy,
            ready_us: self.ready_after_interrupt,
            ack_us: self.ack_after_write,
            first_b_us: driver.first_b().map(|at| at.0 - self.interrupt),
            b_starts: checks.b_starts,
            timeout_us: checks.timeouts.first().map(|at| at.0 - self.interrupt),
            verdict,
        })
    }

    fn ticks(self) -> Result<(u64, Option<u64>), String> {
        let absolute = |delay| {
            self.interrupt
                .checked_add(delay)
                .ok_or("fixture tick overflow")
        };
        let ready = absolute(self.ready_after_interrupt)?;
        let ack = self.ack_after_write.map(absolute).transpose()?;
        let deadline = absolute(CLEAR_DEADLINE_US)?;
        if self.stop < ready || self.stop < deadline || ack.is_some_and(|at| self.stop < at) {
            return Err("stop must cover readiness, any acknowledgement and the deadline".into());
        }
        Ok((ready, ack))
    }

    pub fn run(self, policy: Policy) -> Result<Driver, String> {
        let (ready, ack) = self.ticks()?;
        let mut driver = Driver::new(policy);
        let mut feed = |at, event| driver.feed(at, event).map_err(|e| e.to_string());
        let request = feed(self.interrupt, Event::Interrupt)?;
        if request
            .iter()
            .filter(|output| output.effect == Effect::RequestClear(CONNECTION))
            .count()
            != 1
        {
            return Err("interrupt must request one clear for the active connection".into());
        }
        feed(self.interrupt, Event::ClearWritten)?;
        // The synthetic provider schedules only after receipt. Readiness is
        // queued first for equal ticks, including a zero-delay reply.
        if let Some(at) = ack.filter(|&at| at < ready) {
            feed(at, Event::ClearedAudio(CONNECTION))?;
        }
        feed(ready, Event::ReplyReady(Turn::B))?;
        if let Some(at) = ack.filter(|&at| at >= ready) {
            feed(at, Event::ClearedAudio(CONNECTION))?;
        }
        feed(self.stop, Event::AdvanceTo)?;
        Ok(driver)
    }
}

pub struct Row {
    pub policy: Policy,
    pub ready_us: u64,
    pub ack_us: Option<u64>,
    pub first_b_us: Option<u64>,
    pub b_starts: usize,
    pub timeout_us: Option<u64>,
    pub verdict: Verdict,
}

impl Row {
    pub fn csv(&self) -> String {
        let time = |value: Option<u64>| value.map_or_else(String::new, |us| us.to_string());
        format!(
            "{},{},{},{},{},{}",
            policy_label(self.policy),
            self.ready_us,
            time(self.ack_us),
            time(self.first_b_us),
            self.b_starts,
            self.verdict.label()
        )
    }
}

pub fn policy_label(policy: Policy) -> &'static str {
    match policy {
        Policy::Eager => "eager",
        Policy::Gated => "gated",
    }
}

pub fn matrix() -> Result<Vec<Row>, String> {
    let mut rows = Vec::with_capacity(32);
    for policy in POLICIES {
        for ready_after_interrupt in [0, 20_000, 60_000, 100_000] {
            for ack_after_write in [Some(10_000), Some(40_000), Some(80_000), None] {
                rows.push(
                    Schedule {
                        interrupt: 200_000,
                        ready_after_interrupt,
                        ack_after_write,
                        stop: 1_500_000,
                    }
                    .observe(policy)?,
                );
            }
        }
    }
    Ok(rows)
}

/// Counts of correct releases, risky releases, and observed timeout holds.
pub fn totals(rows: &[Row], policy: Policy) -> [usize; 3] {
    let mut counts = [0; 3];
    for row in rows.iter().filter(|row| row.policy == policy) {
        counts[match row.verdict {
            Verdict::Ok => 0,
            Verdict::Risk => 1,
            Verdict::Hold => 2,
        }] += 1;
    }
    counts
}
