//! Deterministic, single-interruption decision engine for synthetic voice playback.

use std::{error::Error, fmt};

pub const CLEAR_DEADLINE_US: u64 = 120_000;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Tick(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Generation(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Connection {
    pub generation: Generation,
    pub stream: StreamId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Turn {
    A,
    B,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Marker {
    A1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Policy {
    Eager,
    Gated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Interrupt,
    ClearWritten,
    ClearWriteFailed,
    ReplyReady(Turn),
    ClearedAudio(Connection),
    PlayedMarker(Connection, Marker),
    AdvanceTo,
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Input {
    pub at: Tick,
    pub event: Event,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EndReason {
    ClearWriteFailed,
    ClearTimeout,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effect {
    CancelA,
    RequestClear(Connection),
    PlayedA(Marker),
    StartB,
    ClearTimeout,
    End(EndReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Output {
    pub at: Tick,
    pub effect: Effect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionError {
    BackwardTick { previous: Tick, received: Tick },
    DeadlineOverflow { written_at: Tick },
    SecondCycleUnsupported,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BackwardTick { previous, received } => {
                write!(
                    f,
                    "tick {} precedes last accepted tick {}",
                    received.0, previous.0
                )
            }
            Self::DeadlineOverflow { written_at } => {
                write!(f, "clear deadline overflows at write tick {}", written_at.0)
            }
            Self::SecondCycleUnsupported => f.write_str("a second clear cycle is unsupported"),
        }
    }
}

impl Error for TransitionError {}

#[derive(Clone, Copy)]
enum ReplyB {
    Preparing,
    Ready,
    Started,
}

impl ReplyB {
    fn mark_ready(&mut self) {
        if matches!(self, Self::Preparing) {
            *self = Self::Ready;
        }
    }
}

#[derive(Clone, Copy)]
enum Clear {
    AwaitingAck { deadline: Tick },
    Confirmed,
}

enum State {
    PlayingA { marker: Option<Marker> },
    WritingClear { reply: ReplyB },
    Written { clear: Clear, reply: ReplyB },
    Ended,
}

pub struct Engine {
    connection: Connection,
    policy: Policy,
    last_tick: Tick,
    state: State,
}

impl Engine {
    pub fn new(policy: Policy, connection: Connection, start: Tick) -> Self {
        Self {
            connection,
            policy,
            last_tick: start,
            state: State::PlayingA {
                marker: Some(Marker::A1),
            },
        }
    }

    /// Apply one event. Errors preserve the state and last accepted tick.
    pub fn step(&mut self, Input { at, event }: Input) -> Result<Vec<Output>, TransitionError> {
        if at < self.last_tick {
            return Err(TransitionError::BackwardTick {
                previous: self.last_tick,
                received: at,
            });
        }
        if let State::Written {
            clear: Clear::AwaitingAck { deadline },
            ..
        } = self.state
            && at >= deadline
        {
            self.state = State::Ended;
            self.last_tick = at;
            return Ok(vec![
                Output {
                    at: deadline,
                    effect: Effect::ClearTimeout,
                },
                Output {
                    at: deadline,
                    effect: Effect::End(EndReason::ClearTimeout),
                },
            ]);
        }

        let mut outputs = Vec::new();
        let mut emit = |effect| outputs.push(Output { at, effect });
        match (&mut self.state, event) {
            (State::Ended, _) => {}
            (state, Event::Close) => {
                *state = State::Ended;
                emit(Effect::End(EndReason::Closed));
            }
            (state @ State::PlayingA { .. }, Event::Interrupt) => {
                *state = State::WritingClear {
                    reply: ReplyB::Preparing,
                };
                emit(Effect::CancelA);
                emit(Effect::RequestClear(self.connection));
            }
            (State::PlayingA { marker }, Event::PlayedMarker(connection, played))
                if connection == self.connection && *marker == Some(played) =>
            {
                *marker = None;
                emit(Effect::PlayedA(played));
            }
            (state @ State::WritingClear { .. }, Event::ClearWriteFailed) => {
                *state = State::Ended;
                emit(Effect::End(EndReason::ClearWriteFailed));
            }
            (State::WritingClear { reply }, Event::ClearWritten) => {
                let deadline =
                    at.0.checked_add(CLEAR_DEADLINE_US)
                        .map(Tick)
                        .ok_or(TransitionError::DeadlineOverflow { written_at: at })?;
                self.state = State::Written {
                    clear: Clear::AwaitingAck { deadline },
                    reply: *reply,
                };
            }
            (
                State::Written {
                    clear: Clear::Confirmed,
                    ..
                },
                Event::Interrupt,
            ) => {
                return Err(TransitionError::SecondCycleUnsupported);
            }
            (
                State::Written {
                    clear: clear @ Clear::AwaitingAck { .. },
                    ..
                },
                Event::ClearedAudio(connection),
            ) if connection == self.connection => {
                *clear = Clear::Confirmed;
            }
            (
                State::WritingClear { reply } | State::Written { reply, .. },
                Event::ReplyReady(Turn::B),
            ) => {
                reply.mark_ready();
            }
            _ => {}
        }

        if let State::Written {
            clear,
            reply: reply @ ReplyB::Ready,
        } = &mut self.state
            && (self.policy == Policy::Eager || matches!(clear, Clear::Confirmed))
        {
            *reply = ReplyB::Started;
            emit(Effect::StartB);
        }
        self.last_tick = at;
        Ok(outputs)
    }
}
