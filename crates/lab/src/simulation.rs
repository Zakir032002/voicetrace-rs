use std::{cmp::Reverse, collections::BinaryHeap, num::NonZeroU64};

use vt_core::{
    CLEAR_DEADLINE_US, Connection, Effect, EndReason, Engine, Event, Generation, Input, Marker,
    Policy, StreamId, Tick, Turn,
};
use vt_trace::{Event as Record, Outcome, Recorder, Source, WriteFailure};

use crate::scenario::{A_PLAYBACK_US, B_PLAYBACK_US, ReadyOrder, Scenario};
use crate::{Error, Run, Timing, add, sha256};

const CONNECTION: Connection = Connection {
    generation: Generation(1),
    stream: StreamId(1),
};
const OTHER_STREAM: Connection = Connection {
    stream: StreamId(2),
    ..CONNECTION
};
const MAX_WORK: u64 = 64;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Action {
    Interrupt,
    Ready,
    ReadyAfterPending,
    ClearReceipt,
    MatchingAck,
    ForeignAck,
    Expiry,
    APlayed,
    StaleA1,
    BWrite,
    BPlayed,
    Close,
    Horizon,
}

type Key = (u64, u8, u64);

struct Queue {
    jobs: BinaryHeap<(Reverse<Key>, Action)>,
    inserted: u64,
    horizon: u64,
}

impl Queue {
    fn push(&mut self, at: u64, action: Action) -> Result<(), Error> {
        if at > self.horizon {
            return Ok(());
        }
        self.inserted = self
            .inserted
            .checked_add(1)
            .filter(|&n| n <= MAX_WORK)
            .ok_or(Error::WorkLimit)?;
        let priority = match action {
            Action::Expiry => 0,
            Action::Horizon => 2,
            _ => 1,
        };
        self.jobs
            .push((Reverse((at, priority, self.inserted)), action));
        Ok(())
    }
}

pub(super) struct Simulation<'a> {
    scenario: &'a Scenario,
    policy: Policy,
    engine: Engine,
    queue: Queue,
    recorder: Recorder,
    timing: Timing,
    now: u64,
    expiry: Option<u64>,
    expired: bool,
    a_pending: bool,
    #[cfg(test)]
    mute_b: bool,
}

impl<'a> Simulation<'a> {
    pub(super) fn run(scenario: &'a Scenario, policy: Policy) -> Result<Run, Error> {
        Self::new(scenario, policy)?.finish()
    }

    fn new(scenario: &'a Scenario, policy: Policy) -> Result<Self, Error> {
        let mut queue = Queue {
            jobs: BinaryHeap::new(),
            inserted: 0,
            horizon: scenario.stop_at_us,
        };
        let mut recorder = Recorder::new(Source::Synthetic, NonZeroU64::MIN, 256);
        recorder.observe(0, Record::SessionStarted);
        recorder.observe(0, Record::A1Written);
        queue.push(A_PLAYBACK_US, Action::APlayed)?;
        queue.push(scenario.interrupt_at_us, Action::Interrupt)?;
        if let Some(delay) = scenario.close_after_interrupt_us {
            queue.push(add(scenario.interrupt_at_us, delay)?, Action::Close)?;
        }
        queue.push(scenario.stop_at_us, Action::Horizon)?;
        Ok(Self {
            scenario,
            policy,
            engine: Engine::new(policy, CONNECTION, Tick(0)),
            queue,
            recorder,
            timing: Timing::default(),
            now: 0,
            expiry: None,
            expired: false,
            a_pending: true,
            #[cfg(test)]
            mute_b: false,
        })
    }

    fn finish(mut self) -> Result<Run, Error> {
        let outcome = loop {
            let (Reverse((tick, _, _)), action) = self.queue.jobs.pop().ok_or(Error::WorkLimit)?;
            self.now = tick;
            if let Some(outcome) = self.handle(action)? {
                break outcome;
            }
        };
        let mut trace = Vec::new();
        self.recorder
            .finish(self.now, outcome)
            .write(&mut trace)
            .map_err(Error::Trace)?;
        let audit = vt_audit::check(trace.as_slice());
        Ok(Run {
            producer: match self.policy {
                Policy::Eager => "eager",
                Policy::Gated => "gated",
            },
            trace_sha256: sha256(&trace),
            timing: self.timing,
            audit,
            trace,
        })
    }

    fn relative(&self) -> u64 {
        // Called only at and after the scheduled interruption.
        self.now - self.scenario.interrupt_at_us
    }

    fn record(&mut self, event: Record) {
        self.recorder.observe(self.now, event);
    }

    fn handle(&mut self, action: Action) -> Result<Option<Outcome>, Error> {
        match action {
            Action::Interrupt => {
                self.record(Record::Interrupt);
                self.drive(Event::Interrupt)?;
                let ready = match self.scenario.ready_order {
                    ReadyOrder::ReadyFirst => Action::Ready,
                    ReadyOrder::AckFirst => Action::ReadyAfterPending,
                };
                self.queue.push(
                    add(self.now, self.scenario.ready_after_interrupt_us)?,
                    ready,
                )?;
                if let Some(delay) = self.scenario.stale_a1_after_interrupt_us {
                    self.queue.push(add(self.now, delay)?, Action::StaleA1)?;
                }
            }
            Action::ReadyAfterPending => self.queue.push(self.now, Action::Ready)?,
            Action::Ready => {
                self.timing.ready_us = Some(self.relative());
                self.record(Record::ReadyB);
                if !self.expired {
                    self.drive(Event::ReplyReady(Turn::B))?;
                }
            }
            Action::ClearReceipt => {
                if self.scenario.fail_clear_write {
                    self.recorder.write_unknown(
                        self.now,
                        Record::ClearWriteUnknown,
                        WriteFailure::SendOrFlushFailed,
                    );
                    self.drive(Event::ClearWriteFailed)?;
                    return Ok(Some(Outcome::ClearWriteFailed));
                }
                self.record(Record::ClearWritten);
                self.timing.clear_receipt_us = Some(self.relative());
                self.drive(Event::ClearWritten)?;
                let deadline = add(self.now, CLEAR_DEADLINE_US)?;
                self.expiry = Some(deadline);
                self.queue.push(deadline, Action::Expiry)?;
                for (delay, action) in [
                    (self.scenario.clear_ack_after_write_us, Action::MatchingAck),
                    (
                        self.scenario.wrong_stream_ack_after_write_us,
                        Action::ForeignAck,
                    ),
                    (
                        self.scenario.duplicate_ack_after_write_us,
                        Action::MatchingAck,
                    ),
                ] {
                    if let Some(delay) = delay {
                        self.queue.push(add(self.now, delay)?, action)?;
                    }
                }
            }
            Action::MatchingAck => {
                self.record(Record::ClearAckRx);
                let relative = self.relative();
                self.timing.matching_ack_received_us.get_or_insert(relative);
                if !self.expired {
                    // A due expiry always runs ahead of this normal input.
                    if self.expiry.take().is_some() {
                        self.timing.qualifying_ack_us = Some(relative);
                    }
                    self.drive(Event::ClearedAudio(CONNECTION))?;
                }
            }
            Action::ForeignAck => {
                self.record(Record::OtherStreamAckRx);
                if !self.expired {
                    self.drive(Event::ClearedAudio(OTHER_STREAM))?;
                }
            }
            Action::Expiry if self.expiry == Some(self.now) => self.drive(Event::AdvanceTo)?,
            Action::Expiry => {}
            Action::APlayed if self.a_pending => {
                self.drive(Event::PlayedMarker(CONNECTION, Marker::A1))?
            }
            Action::APlayed => {}
            Action::StaleA1 => self.record(Record::StaleA1),
            Action::BWrite if !self.expired => {
                #[cfg(test)]
                if self.mute_b {
                    return Ok(None);
                }
                self.timing.first_b_written_us = Some(self.relative());
                self.record(Record::FirstBWritten);
                self.record(Record::B1Written);
                self.queue
                    .push(add(self.now, B_PLAYBACK_US)?, Action::BPlayed)?;
            }
            Action::BWrite => {}
            Action::BPlayed => {
                self.record(Record::B1Played);
                if !self.expired {
                    self.record(Record::StopWritten);
                    self.record(Record::PeerClosed);
                    self.drive(Event::Close)?;
                    return Ok(Some(Outcome::Completed));
                }
            }
            Action::Close => {
                self.record(Record::PeerClosed);
                self.drive(Event::Close)?;
                return Ok(Some(self.incomplete(Outcome::Disconnected)));
            }
            Action::Horizon => {
                self.drive(Event::Close)?;
                return Ok(Some(self.incomplete(Outcome::SessionTimeout)));
            }
        }
        Ok(None)
    }

    fn incomplete(&self, otherwise: Outcome) -> Outcome {
        if self.expired {
            Outcome::ClearTimeout
        } else {
            otherwise
        }
    }

    fn drive(&mut self, event: Event) -> Result<(), Error> {
        let outputs = self
            .engine
            .step(Input {
                at: Tick(self.now),
                event,
            })
            .map_err(Error::Engine)?;
        for output in outputs {
            match output.effect {
                Effect::CancelA => self.a_pending = false,
                Effect::RequestClear(_) => {
                    self.record(Record::ClearRequested);
                    self.queue.push(
                        add(self.now, self.scenario.clear_write_delay_us)?,
                        Action::ClearReceipt,
                    )?;
                }
                Effect::PlayedA(_) => {
                    self.a_pending = false;
                    self.record(Record::A1Played);
                }
                Effect::StartB => {
                    self.record(Record::StartB);
                    self.queue.push(self.now, Action::BWrite)?;
                }
                Effect::ClearTimeout => {
                    self.expiry = None;
                    self.expired = true;
                    self.timing.timeout_us = Some(output.at.0 - self.scenario.interrupt_at_us);
                    self.recorder.timeout(self.now, output.at.0);
                }
                Effect::End(EndReason::ClearTimeout) => {
                    // The engine is terminal. Keep observing already scheduled peer
                    // traffic through close or the horizon to distinguish late and absent acks.
                }
                Effect::End(EndReason::ClearWriteFailed | EndReason::Closed) => {
                    self.expiry = None;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vt_audit::Verdict;

    #[test]
    fn muted_write_fails_progress_at_the_actual_horizon() {
        let scenario = Scenario::parse(include_bytes!("../../../fixtures/delayed.toml")).unwrap();
        let mut simulation = Simulation::new(&scenario, Policy::Gated).unwrap();
        simulation.mute_b = true;
        let run = simulation.finish().unwrap();
        assert_eq!(run.timing.qualifying_ack_us, Some(80_000));
        assert_eq!(run.timing.first_b_written_us, None);
        assert_eq!(run.audit.session_outcome, Some(Outcome::SessionTimeout));
        assert_eq!(
            (run.audit.verdict, run.audit.code),
            (Verdict::Fail, "stuck")
        );
        let trace = vt_trace::read(run.trace.as_slice()).unwrap();
        assert!(trace.rows().iter().any(|row| row.event == Record::StartB));
        assert_eq!(trace.rows().last().unwrap().us, scenario.stop_at_us);
    }

    #[test]
    fn queue_orders_expiry_then_tied_inputs_in_insertion_order() {
        let mut queue = Queue {
            jobs: BinaryHeap::new(),
            inserted: 0,
            horizon: 10,
        };
        for (at, action) in [
            (10, Action::Horizon),
            (9, Action::MatchingAck),
            (8, Action::Interrupt),
            (9, Action::Ready),
            (9, Action::Expiry),
            (11, Action::Close),
        ] {
            queue.push(at, action).unwrap();
        }
        for action in [
            Action::Interrupt,
            Action::Expiry,
            Action::MatchingAck,
            Action::Ready,
            Action::Horizon,
        ] {
            assert!(queue.jobs.pop().unwrap().1 == action);
        }
        assert!(queue.jobs.is_empty());
        for _ in queue.inserted..MAX_WORK {
            queue.push(10, Action::Ready).unwrap();
        }
        assert!(matches!(
            queue.push(10, Action::Ready),
            Err(Error::WorkLimit)
        ));
        let at_limit = queue.jobs.len();
        for _ in 0..128 {
            assert!(matches!(
                queue.push(10, Action::Ready),
                Err(Error::WorkLimit)
            ));
        }
        assert_eq!(queue.jobs.len(), at_limit);
        assert_eq!(queue.inserted, MAX_WORK);
    }
}
