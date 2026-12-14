//! Deterministic application control for logical interruptions on one stream.

use vt_core::{
    Connection, Effect, EndReason, Engine, Event, Input, Policy, Tick, TransitionError, Turn,
};

use crate::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CycleId(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Intent(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Signal {
    Interrupt(Intent),
    Ready(Intent),
    ClearWritten(CycleId),
    ClearWriteFailed(CycleId),
    Ack(Connection),
    Wake(CycleId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Clear {
        cycle: CycleId,
        connection: Connection,
    },
    Release(Intent),
    End(EndReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Observation {
    pub at: Tick,
    pub action: Action,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteState {
    Writing,
    AwaitingAck,
    Confirmed,
}

struct Pending {
    cycle: CycleId,
    engine: Engine,
    intent: Intent,
    ready: bool,
    write: WriteState,
}

impl Pending {
    fn step(&mut self, at: Tick, event: Event) -> Result<Option<Observation>, Error> {
        let outputs = self
            .engine
            .step(Input { at, event })
            .map_err(Error::Engine)?;
        Ok(outputs.into_iter().find_map(|output| {
            let action = match output.effect {
                Effect::RequestClear(connection) => Action::Clear {
                    cycle: self.cycle,
                    connection,
                },
                Effect::StartB => Action::Release(self.intent),
                Effect::End(reason) => Action::End(reason),
                _ => return None,
            };
            Some(Observation {
                at: output.at,
                action,
            })
        }))
    }
}

/// A fresh gated engine owns each physical clear. The control holds logical
/// readiness outside that engine so a superseded reply cannot be released.
pub struct Control {
    connection: Connection,
    last: Tick,
    issued: u64,
    pending: Option<Pending>,
    ended: bool,
}

impl Control {
    pub fn new(connection: Connection, start: Tick) -> Self {
        Self {
            connection,
            last: start,
            issued: 0,
            pending: None,
            ended: false,
        }
    }

    pub fn step(&mut self, at: Tick, signal: Signal) -> Result<Option<Observation>, Error> {
        if at < self.last {
            return Err(Error::Engine(TransitionError::BackwardTick {
                previous: self.last,
                received: at,
            }));
        }
        let observation = if self.ended {
            None
        } else if let Some(pending) = self.pending.as_mut() {
            Self::advance(pending, self.connection, at, signal)?
        } else if let Signal::Interrupt(intent) = signal {
            let next = self.issued.checked_add(1).ok_or(Error::WorkLimit)?;
            let mut pending = Pending {
                cycle: CycleId(next),
                engine: Engine::new(Policy::Gated, self.connection, at),
                intent,
                ready: false,
                write: WriteState::Writing,
            };
            let action = pending.step(at, Event::Interrupt)?;
            self.issued = next;
            self.pending = Some(pending);
            action
        } else {
            None
        };
        if let Some(observation) = observation {
            match observation.action {
                Action::Release(_) => self.pending = None,
                Action::End(_) => {
                    self.ended = true;
                    self.pending = None;
                }
                Action::Clear { .. } => {}
            }
        }
        self.last = at;
        Ok(observation)
    }

    fn advance(
        pending: &mut Pending,
        connection: Connection,
        at: Tick,
        signal: Signal,
    ) -> Result<Option<Observation>, Error> {
        match signal {
            Signal::Wake(cycle) | Signal::ClearWritten(cycle) | Signal::ClearWriteFailed(cycle)
                if cycle != pending.cycle =>
            {
                return Ok(None);
            }
            _ => {}
        }

        // At a tied deadline vt-core expires the clear before processing any
        // acknowledgement or readiness. Logical changes never rearm it.
        let (event, write) = match signal {
            Signal::ClearWritten(_) if pending.write == WriteState::Writing => {
                (Event::ClearWritten, Some(WriteState::AwaitingAck))
            }
            Signal::ClearWriteFailed(_) if pending.write == WriteState::Writing => {
                (Event::ClearWriteFailed, None)
            }
            Signal::Ack(ack) if ack == connection && pending.write == WriteState::AwaitingAck => {
                (Event::ClearedAudio(ack), Some(WriteState::Confirmed))
            }
            _ => (Event::AdvanceTo, None),
        };
        if let Some(action) = pending.step(at, event)? {
            return Ok(Some(action));
        }
        if let Some(write) = write {
            pending.write = write;
        }
        match signal {
            Signal::Interrupt(intent) if intent != pending.intent => {
                pending.intent = intent;
                pending.ready = false;
            }
            Signal::Ready(intent) if intent == pending.intent => pending.ready = true,
            _ => {}
        }
        if pending.ready && pending.write == WriteState::Confirmed {
            pending.step(at, Event::ReplyReady(Turn::B))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vt_core::{CLEAR_DEADLINE_US, Generation, StreamId};

    const CONNECTION: Connection = Connection {
        generation: Generation(2),
        stream: StreamId(11),
    };
    const B: Intent = Intent(1);
    const C: Intent = Intent(2);

    fn event(control: &mut Control, us: u64, signal: Signal) -> Option<Observation> {
        control.step(Tick(us), signal).unwrap()
    }

    fn new_clear(control: &mut Control, us: u64, intent: Intent) -> CycleId {
        let observation = event(control, us, Signal::Interrupt(intent)).unwrap();
        let Action::Clear { cycle, connection } = observation.action else {
            panic!("{observation:?}")
        };
        assert_eq!(connection, CONNECTION);
        assert_eq!(observation.at, Tick(us));
        cycle
    }

    fn expect_release(control: &mut Control, us: u64, signal: Signal, intent: Intent) {
        assert_eq!(
            event(control, us, signal),
            Some(Observation {
                at: Tick(us),
                action: Action::Release(intent),
            })
        );
    }

    #[test]
    fn superseding_reply_shares_one_physical_clear_and_never_releases_b() {
        let mut control = Control::new(CONNECTION, Tick(0));
        let first = new_clear(&mut control, 0, B);
        assert_eq!(event(&mut control, 0, Signal::ClearWritten(first)), None);
        assert_eq!(event(&mut control, 20_000, Signal::Ready(B)), None);
        assert_eq!(event(&mut control, 30_000, Signal::Interrupt(C)), None);
        assert_eq!(event(&mut control, 50_000, Signal::Ready(C)), None);
        assert_eq!(event(&mut control, 60_000, Signal::Ready(B)), None);
        expect_release(&mut control, 80_000, Signal::Ack(CONNECTION), C);
        assert_eq!(event(&mut control, 80_000, Signal::Ready(C)), None);
        assert_eq!(event(&mut control, 80_001, Signal::Ack(CONNECTION)), None);
    }

    #[test]
    fn requires_both_inputs_in_either_order_including_tied_ticks() {
        for (first, second) in [
            (Signal::Ready(B), Signal::Ack(CONNECTION)),
            (Signal::Ack(CONNECTION), Signal::Ready(B)),
        ] {
            for delta in [0, 5_000] {
                let mut control = Control::new(CONNECTION, Tick(0));
                let cycle = new_clear(&mut control, 0, B);
                assert_eq!(event(&mut control, 0, Signal::ClearWritten(cycle)), None);
                assert_eq!(event(&mut control, 50_000, first), None);
                assert_eq!(event(&mut control, 50_000, first), None);
                expect_release(&mut control, 50_000 + delta, second, B);
            }
        }
    }

    #[test]
    fn fresh_clear_ignores_retired_timer_wrong_connection_and_ack_before_write() {
        let mut control = Control::new(CONNECTION, Tick(0));
        let first = new_clear(&mut control, 0, B);
        assert_eq!(event(&mut control, 0, Signal::ClearWritten(first)), None);
        assert_eq!(event(&mut control, 10_000, Signal::Ready(B)), None);
        expect_release(&mut control, 80_000, Signal::Ack(CONNECTION), B);

        let next = new_clear(&mut control, 90_000, C);
        assert_ne!(first, next);
        assert_eq!(event(&mut control, 90_001, Signal::Ack(CONNECTION)), None);
        assert_eq!(
            event(&mut control, 91_000, Signal::ClearWritten(next)),
            None
        );
        assert_eq!(event(&mut control, 100_000, Signal::Ready(C)), None);
        assert_eq!(event(&mut control, 120_000, Signal::Wake(first)), None);
        assert_eq!(
            event(&mut control, 121_000, Signal::ClearWriteFailed(first)),
            None
        );
        for connection in [
            Connection {
                stream: StreamId(12),
                ..CONNECTION
            },
            Connection {
                generation: Generation(1),
                ..CONNECTION
            },
        ] {
            assert_eq!(event(&mut control, 130_000, Signal::Ack(connection)), None);
        }
        expect_release(&mut control, 170_000, Signal::Ack(CONNECTION), C);
        assert_eq!(event(&mut control, 171_000, Signal::Ack(CONNECTION)), None);
    }

    #[test]
    fn original_deadline_wins_at_the_edge_and_lost_ack_ends_the_channel() {
        for edge in [Signal::Ack(CONNECTION), Signal::Ready(C)] {
            let mut control = Control::new(CONNECTION, Tick(0));
            let first = new_clear(&mut control, 0, B);
            assert_eq!(event(&mut control, 0, Signal::ClearWritten(first)), None);
            assert_eq!(event(&mut control, 30_000, Signal::Interrupt(C)), None);
            assert_eq!(
                event(&mut control, CLEAR_DEADLINE_US - 1, Signal::Wake(first)),
                None
            );
            assert_eq!(
                event(&mut control, CLEAR_DEADLINE_US, edge),
                Some(Observation {
                    at: Tick(CLEAR_DEADLINE_US),
                    action: Action::End(EndReason::ClearTimeout),
                })
            );
            assert_eq!(
                event(&mut control, 130_000, Signal::Interrupt(Intent(3))),
                None
            );
            assert_eq!(event(&mut control, 130_001, Signal::Ack(CONNECTION)), None);
        }
    }

    #[test]
    fn partial_clear_write_cannot_authorize_release_or_a_new_clear() {
        let mut control = Control::new(CONNECTION, Tick(0));
        let token = new_clear(&mut control, 0, B);
        assert_eq!(event(&mut control, 10_000, Signal::Ready(B)), None);
        assert_eq!(event(&mut control, 20_000, Signal::Ack(CONNECTION)), None);
        assert_eq!(
            event(&mut control, 30_000, Signal::ClearWriteFailed(token)),
            Some(Observation {
                at: Tick(30_000),
                action: Action::End(EndReason::ClearWriteFailed),
            })
        );
        assert_eq!(
            event(&mut control, 40_000, Signal::ClearWritten(token)),
            None
        );
        assert_eq!(event(&mut control, 50_000, Signal::Interrupt(C)), None);
    }
}
