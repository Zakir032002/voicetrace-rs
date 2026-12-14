use std::{collections::VecDeque, future::ready, num::NonZeroU64, time::Duration};

use axum::extract::ws::{Message, WebSocket, close_code};
use futures_util::{Sink, SinkExt, StreamExt};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use vt_core::{
    CLEAR_DEADLINE_US, Connection, Effect, EndReason, Engine, Event, Generation, Input, Marker,
    Output, Policy, StreamId, Tick, Turn,
};

use vt_trace::{Event as Record, Recorder, Source, WriteFailure};

use crate::{
    Capture,
    audio::{self, CONTENT_TYPE, SAMPLE_RATE},
    protocol::{self, Audio, Command, Incoming, ProtocolError, Start},
    report::{Observation as Seen, Outcome, Summary},
};

const START_LIMIT: Duration = Duration::from_secs(2);
const SESSION_LIMIT: Duration = Duration::from_secs(8);
const WRITE_LIMIT: Duration = Duration::from_millis(500);
const MARKER_LIMIT: Duration = Duration::from_secs(1);
const CLOSE_LIMIT: Duration = Duration::from_secs(1);
const INTERRUPT_DELAY: Duration = Duration::from_millis(200);
const READY_DELAY: Duration = Duration::from_millis(20);
const MAX_MESSAGES: usize = 1024;

#[derive(Clone, Copy)]
enum Phase {
    AwaitMedia,
    SendingA,
    PlayingA(Instant),
    Interrupted,
    SendingB,
    AwaitBMarker(Instant),
    AwaitPeerClose(Instant),
}

struct Session<S> {
    socket: S,
    engine: Engine,
    connection: Connection,
    stream_id: String,
    origin: Instant,
    end_at: Instant,
    phase: Phase,
    ready_at: Option<Instant>,
    clear_deadline: Option<Instant>,
    a_audio: String,
    b_audio: String,
    summary: Summary,
    recorder: Option<Recorder>,
}

pub(crate) async fn run(mut socket: WebSocket, generation: u64, capture: bool) -> Capture {
    let upgraded_at = Instant::now();
    let mut recorder = capture.then(|| {
        let generation = NonZeroU64::new(generation).expect("positive local generation");
        let mut recorder = Recorder::new(Source::Loopback, generation, 256);
        recorder.observe(0, Record::SessionStarted);
        recorder
    });
    let mut summary = Summary::new(generation);
    let mut message_count = 0;
    let start = timeout(
        START_LIMIT,
        wait_for_start(
            &mut socket,
            &mut summary,
            &mut message_count,
            recorder.as_mut().map(|recorder| (recorder, upgraded_at)),
        ),
    )
    .await
    .unwrap_or(Err(Outcome::StartTimeout));
    let start = match start {
        Ok(start) => start,
        Err(outcome) => {
            summary.outcome = outcome;
            let _ = timeout(WRITE_LIMIT, socket.close()).await;
            let us = upgraded_at.elapsed().as_micros() as u64;
            let trace = recorder.map(|recorder| recorder.finish(us, outcome.into()));
            return Capture { summary, trace };
        }
    };

    let mut session = Session::new(socket, start.stream_id, summary);
    session.recorder = recorder;
    let outcome = session.run_active(message_count).await;
    // Close retires work even for local failures. It has no application writes.
    let _ = session.drive(Event::Close).await;
    if !matches!(
        outcome,
        Outcome::Completed | Outcome::Disconnected | Outcome::CloseHandshakeFailed
    ) {
        let _ = timeout(WRITE_LIMIT, session.socket.close()).await;
    }
    session.summary.outcome = outcome;
    let end = session.tick().0;
    let trace = session
        .recorder
        .take()
        .map(|recorder| recorder.finish(end, outcome.into()));
    Capture {
        summary: session.summary,
        trace,
    }
}

async fn wait_for_start(
    socket: &mut WebSocket,
    summary: &mut Summary,
    message_count: &mut usize,
    capture: Option<(&mut Recorder, Instant)>,
) -> Result<Start, Outcome> {
    loop {
        let frame = receive(socket.next().await, message_count)?;
        match frame {
            Message::Text(text) => match protocol::parse(&text).map_err(|e| summary.invalid(e))? {
                Incoming::Start { start, .. } => {
                    start.validate().map_err(|e| summary.invalid(e))?;
                    return Ok(start);
                }
                Incoming::Dtmf => {}
                _ => return Err(summary.invalid(ProtocolError::ExpectedStart)),
            },
            Message::Binary(_) => return Err(summary.invalid(ProtocolError::BinaryFrame)),
            Message::Close(_) => {
                if let Some((recorder, upgraded_at)) = capture {
                    recorder.observe(upgraded_at.elapsed().as_micros() as u64, Record::PeerClosed);
                }
                let _ = timeout(WRITE_LIMIT, socket.flush()).await;
                return Err(Outcome::Disconnected);
            }
            Message::Ping(_) | Message::Pong(_) => {}
        }
    }
}

fn receive(
    frame: Option<Result<Message, axum::Error>>,
    count: &mut usize,
) -> Result<Message, Outcome> {
    let message = frame
        .ok_or(Outcome::Disconnected)?
        .map_err(|_| Outcome::SocketReadFailed)?;
    *count += 1;
    if *count > MAX_MESSAGES {
        return Err(Outcome::FrameLimit);
    }
    Ok(message)
}

impl Session<WebSocket> {
    async fn run_active(&mut self, mut message_count: usize) -> Outcome {
        loop {
            let wake = self.next_wake();
            let pending_audio = matches!(self.phase, Phase::SendingA | Phase::SendingB);
            let result = tokio::select! {
                biased;
                _ = sleep_until(wake) => self.on_timer().await,
                frame = self.socket.next() => {
                    match receive(frame, &mut message_count) {
                        Ok(Message::Close(frame)) => {
                            let now = Instant::now();
                            let at = self.tick_at(now);
                            self.observe(Seen::PeerClosed, at);
                            let expected = matches!(self.phase, Phase::AwaitPeerClose(deadline) if now < deadline)
                                && frame.is_none_or(|frame| frame.code == close_code::NORMAL);
                            let ended = self.drive_at(at, Event::Close).await;
                            let flushed = timeout(WRITE_LIMIT, self.socket.flush()).await;
                            if let Err(outcome) = ended {
                                return outcome;
                            }
                            return match (expected, flushed) {
                                (false, _) => Outcome::Disconnected,
                                (true, Ok(Ok(()))) => Outcome::Completed,
                                (true, _) => Outcome::CloseHandshakeFailed,
                            };
                        }
                        Ok(Message::Text(text)) => {
                            match protocol::parse(&text) {
                                Ok(input) => self.on_input(input).await,
                                Err(error) => Err(self.summary.invalid(error)),
                            }
                        }
                        Ok(Message::Binary(_)) => Err(self.summary.invalid(ProtocolError::BinaryFrame)),
                        Ok(Message::Ping(_) | Message::Pong(_)) => Ok(()),
                        Err(outcome) => Err(outcome),
                    }
                }
                // Read already-available frames before the next application send.
                // This also observes premature markers while an audio batch is in flight.
                _ = ready(()), if pending_audio => self.write_audio_or_marker().await,
            };
            if let Err(outcome) = result {
                return outcome;
            }
        }
    }
}

impl<S: Sink<Message> + Unpin> Session<S> {
    fn new(socket: S, stream_id: String, summary: Summary) -> Self {
        let origin = Instant::now();
        let connection = Connection {
            generation: Generation(summary.generation),
            stream: StreamId(1),
        };
        Self {
            socket,
            engine: Engine::new(Policy::Gated, connection, Tick(0)),
            connection,
            stream_id,
            origin,
            end_at: origin + SESSION_LIMIT,
            phase: Phase::AwaitMedia,
            ready_at: None,
            clear_deadline: None,
            a_audio: audio::fixture(Turn::A),
            b_audio: audio::fixture(Turn::B),
            summary,
            recorder: None,
        }
    }

    fn tick_at(&self, at: Instant) -> Tick {
        // The loop caps session lifetime, so elapsed microseconds fit comfortably in u64.
        Tick(at.duration_since(self.origin).as_micros() as u64)
    }

    fn tick(&self) -> Tick {
        self.tick_at(Instant::now())
    }

    fn record(&mut self, event: Record, at: Tick) {
        if let Some(recorder) = &mut self.recorder {
            recorder.observe(at.0, event);
        }
    }

    fn observe(&mut self, seen: Seen, at: Tick) {
        self.summary.observe(seen, at);
        let event = match seen {
            Seen::A1Written => Record::A1Written,
            Seen::A1Played => Record::A1Played,
            Seen::Interrupt => Record::Interrupt,
            Seen::ClearWritten => Record::ClearWritten,
            Seen::ReadyB => Record::ReadyB,
            Seen::FirstBWritten => Record::FirstBWritten,
            Seen::B1Written => Record::B1Written,
            Seen::B1Played => Record::B1Played,
            Seen::StopWritten => Record::StopWritten,
            Seen::PeerClosed => Record::PeerClosed,
            // Acknowledgement input and logical expiry use their own capture sites.
            Seen::ClearAck | Seen::ClearTimeout | Seen::StartB => return,
        };
        self.record(event, at);
    }

    fn phase_wake(&self) -> Option<Instant> {
        match self.phase {
            Phase::PlayingA(at) | Phase::AwaitBMarker(at) | Phase::AwaitPeerClose(at) => Some(at),
            _ => None,
        }
    }

    fn next_wake(&self) -> Instant {
        [self.phase_wake(), self.ready_at, self.clear_deadline]
            .into_iter()
            .flatten()
            .fold(self.end_at, Instant::min)
    }

    async fn on_timer(&mut self) -> Result<(), Outcome> {
        let now = Instant::now();
        if self.clear_deadline.is_some_and(|at| now >= at) {
            return self.drive(Event::AdvanceTo).await;
        }
        if now >= self.end_at {
            return Err(Outcome::SessionTimeout);
        }
        if self.ready_at.is_some_and(|at| now >= at) {
            self.ready_at = None;
            let at = self.tick_at(now);
            self.observe(Seen::ReadyB, at);
            return self.drive_at(at, Event::ReplyReady(Turn::B)).await;
        }
        match self.phase {
            Phase::PlayingA(at) if now >= at => {
                let at = self.tick_at(now);
                self.observe(Seen::Interrupt, at);
                let ready_at = now + READY_DELAY;
                self.ready_at = Some(ready_at);
                self.summary.ready_b_planned_us = Some(self.tick_at(ready_at).0);
                self.drive_at(at, Event::Interrupt).await
            }
            Phase::AwaitBMarker(at) if now >= at => Err(Outcome::MarkerTimeout),
            Phase::AwaitPeerClose(at) if now >= at => Err(Outcome::ShutdownTimeout),
            _ => Ok(()),
        }
    }

    async fn on_input(&mut self, input: Incoming) -> Result<(), Outcome> {
        match input {
            Incoming::Start { .. } => Err(self.summary.invalid(ProtocolError::DuplicateStart)),
            Incoming::Media {
                stream_id, media, ..
            } => {
                if stream_id != self.stream_id {
                    return Err(self.summary.invalid(ProtocolError::InvalidStream));
                }
                media.validate().map_err(|e| self.summary.invalid(e))?;
                self.summary.media_rx += 1;
                if matches!(self.phase, Phase::AwaitMedia) {
                    self.phase = Phase::SendingA;
                }
                Ok(())
            }
            Incoming::PlayedStream { name, stream_id } => {
                if stream_id.is_some_and(|id| id != self.stream_id) {
                    self.record(Record::IgnoredMarker, self.tick());
                    return Ok(());
                }
                match name.as_str() {
                    "a1" if !matches!(self.phase, Phase::AwaitMedia | Phase::SendingA) => {
                        let at = self.tick();
                        let outputs =
                            self.transition(at, Event::PlayedMarker(self.connection, Marker::A1))?;
                        if !outputs
                            .iter()
                            .any(|output| matches!(output.effect, Effect::PlayedA(_)))
                        {
                            self.record(Record::StaleA1, at);
                        }
                        self.apply(outputs).await
                    }
                    "a1" => {
                        self.record(Record::StaleA1, self.tick());
                        Ok(())
                    }
                    "b1" if matches!(self.phase, Phase::AwaitBMarker(_)) => {
                        if self.phase_wake().is_some_and(|at| Instant::now() >= at) {
                            self.record(Record::IgnoredMarker, self.tick());
                            return Err(Outcome::MarkerTimeout);
                        }
                        self.observe(Seen::B1Played, self.tick());
                        send(
                            &mut self.socket,
                            self.end_at,
                            &Command::Stop {
                                stream_id: &self.stream_id,
                            },
                        )
                        .await
                        .map_err(|_| Outcome::StopWriteFailed)?;
                        self.observe(Seen::StopWritten, self.tick());
                        self.phase = Phase::AwaitPeerClose(Instant::now() + CLOSE_LIMIT);
                        Ok(())
                    }
                    _ => {
                        self.record(Record::IgnoredMarker, self.tick());
                        Ok(())
                    }
                }
            }
            Incoming::ClearedAudio { stream_id } => {
                let at = self.tick();
                if stream_id != self.stream_id {
                    self.record(Record::OtherStreamAckRx, at);
                    return Ok(());
                }
                self.record(Record::ClearAckRx, at);
                if self.clear_deadline.is_none() {
                    return Ok(());
                }
                let outputs = self.transition(at, Event::ClearedAudio(self.connection))?;
                if !outputs
                    .iter()
                    .any(|output| output.effect == Effect::ClearTimeout)
                {
                    self.observe(Seen::ClearAck, at);
                    self.clear_deadline = None;
                }
                self.apply(outputs).await
            }
            Incoming::Dtmf => Ok(()),
        }
    }

    fn transition(&mut self, at: Tick, event: Event) -> Result<Vec<Output>, Outcome> {
        self.engine
            .step(Input { at, event })
            .map_err(|_| Outcome::CoreError)
    }

    async fn drive(&mut self, event: Event) -> Result<(), Outcome> {
        self.drive_at(self.tick(), event).await
    }

    async fn drive_at(&mut self, at: Tick, event: Event) -> Result<(), Outcome> {
        let outputs = self.transition(at, event)?;
        self.apply(outputs).await
    }

    async fn apply(&mut self, outputs: Vec<Output>) -> Result<(), Outcome> {
        let mut outputs = VecDeque::from(outputs);
        let mut result = Ok(());
        while let Some(Output { effect, at }) = outputs.pop_front() {
            match effect {
                Effect::CancelA => self.phase = Phase::Interrupted,
                Effect::RequestClear(connection) => {
                    if connection != self.connection {
                        return Err(Outcome::CoreError);
                    }
                    self.record(Record::ClearRequested, self.tick());
                    let write = send(
                        &mut self.socket,
                        self.end_at,
                        &Command::ClearAudio {
                            stream_id: &self.stream_id,
                        },
                    )
                    .await;
                    let receipt_at = self.tick();
                    let event = match write {
                        Ok(()) => {
                            self.summary.clear_writes += 1;
                            self.observe(Seen::ClearWritten, receipt_at);
                            self.clear_deadline = Some(
                                self.origin
                                    + Duration::from_micros(receipt_at.0 + CLEAR_DEADLINE_US),
                            );
                            Event::ClearWritten
                        }
                        Err(reason) => {
                            if let Some(recorder) = &mut self.recorder {
                                recorder.write_unknown(
                                    receipt_at.0,
                                    Record::ClearWriteUnknown,
                                    reason,
                                );
                            }
                            Event::ClearWriteFailed
                        }
                    };
                    outputs.extend(self.transition(receipt_at, event)?);
                }
                Effect::PlayedA(_) => {
                    self.summary.a1_seen_before_interrupt = true;
                    self.observe(Seen::A1Played, at);
                }
                Effect::StartB => {
                    self.summary.observe(Seen::StartB, at);
                    self.record(Record::StartB, self.tick());
                    self.phase = Phase::SendingB;
                }
                Effect::ClearTimeout => {
                    self.clear_deadline = None;
                    self.summary.timeouts += 1;
                    self.observe(Seen::ClearTimeout, at);
                    let observed = self.tick().0;
                    if let Some(recorder) = &mut self.recorder {
                        recorder.timeout(observed, at.0);
                    }
                }
                Effect::End(reason) => {
                    self.clear_deadline = None;
                    self.ready_at = None;
                    self.summary.engine_end = Some(match reason {
                        EndReason::Closed => "closed",
                        EndReason::ClearTimeout => "clear_timeout",
                        EndReason::ClearWriteFailed => "clear_write_failed",
                    });
                    result = match reason {
                        EndReason::Closed => Ok(()),
                        EndReason::ClearTimeout => Err(Outcome::ClearTimeout),
                        EndReason::ClearWriteFailed => Err(Outcome::ClearWriteFailed),
                    };
                }
            }
        }
        result
    }

    async fn write_audio_or_marker(&mut self) -> Result<(), Outcome> {
        let (payload, sent, frame_count, marker) = match self.phase {
            Phase::SendingA => (&self.a_audio, self.summary.a_frames, 40, "a1"),
            Phase::SendingB => (&self.b_audio, self.summary.b_frames, 20, "b1"),
            _ => return Err(Outcome::CoreError),
        };
        if sent < frame_count {
            let write = send(
                &mut self.socket,
                self.end_at,
                &Command::PlayAudio {
                    stream_id: &self.stream_id,
                    media: Audio {
                        payload,
                        content_type: CONTENT_TYPE,
                        sample_rate: SAMPLE_RATE,
                    },
                },
            )
            .await;
            if let Err(reason) = write {
                let at = self.tick().0;
                if matches!(self.phase, Phase::SendingB)
                    && let Some(recorder) = &mut self.recorder
                {
                    recorder.write_unknown(at, Record::BWriteUnknown, reason);
                }
                return Err(Outcome::AudioWriteFailed);
            }
            if matches!(self.phase, Phase::SendingA) {
                self.summary.a_frames += 1;
            } else {
                if sent == 0 {
                    self.observe(Seen::FirstBWritten, self.tick());
                    self.summary.b_starts += 1;
                }
                self.summary.b_frames += 1;
            }
            return Ok(());
        }

        send(
            &mut self.socket,
            self.end_at,
            &Command::Checkpoint {
                stream_id: &self.stream_id,
                name: marker,
            },
        )
        .await
        .map_err(|_| Outcome::MarkerWriteFailed)?;
        let now = Instant::now();
        if matches!(self.phase, Phase::SendingA) {
            self.observe(Seen::A1Written, self.tick_at(now));
            self.phase = Phase::PlayingA(now + INTERRUPT_DELAY);
        } else {
            self.observe(Seen::B1Written, self.tick_at(now));
            self.phase = Phase::AwaitBMarker(now + MARKER_LIMIT);
        }
        Ok(())
    }
}

// SinkExt::send includes flush. Cancellation or error leaves delivery uncertain.
async fn send<S: Sink<Message> + Unpin>(
    socket: &mut S,
    end_at: Instant,
    command: &Command<'_>,
) -> Result<(), WriteFailure> {
    let text = serde_json::to_string(command).map_err(|_| WriteFailure::SendOrFlushFailed)?;
    let deadline = end_at.min(Instant::now() + WRITE_LIMIT);
    if Instant::now() >= deadline {
        return Err(WriteFailure::WriteDeadline);
    }
    timeout_at(deadline, socket.send(Message::Text(text.into())))
        .await
        .map_err(|_| WriteFailure::WriteDeadline)?
        .map_err(|_| WriteFailure::SendOrFlushFailed)
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::time::Sleep;

    use super::*;

    #[derive(Default)]
    struct TestSink {
        attempts: usize,
        fail_flush: bool,
        flush_delay: Option<Pin<Box<Sleep>>>,
    }

    impl Sink<Message> for TestSink {
        type Error = ();

        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }

        fn start_send(mut self: Pin<&mut Self>, _: Message) -> Result<(), ()> {
            self.attempts += 1;
            Ok(())
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
            if self.fail_flush {
                return Poll::Ready(Err(()));
            }
            if let Some(delay) = &mut self.flush_delay {
                if delay.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                self.flush_delay = None;
            }
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn interruption(sink: TestSink) -> Session<TestSink> {
        let mut session = Session::new(sink, "test-stream".into(), Summary::new(1));
        session.phase = Phase::PlayingA(Instant::now());
        session
    }

    fn confirmation() -> Incoming {
        Incoming::ClearedAudio {
            stream_id: "test-stream".into(),
        }
    }

    fn begin_fault_capture(session: &mut Session<TestSink>) {
        let mut recorder = Recorder::new(Source::Loopback, NonZeroU64::MIN, 16);
        recorder.observe(0, Record::SessionStarted);
        recorder.observe(0, Record::A1Written);
        session.recorder = Some(recorder);
    }

    fn verify_uncertain_write(
        mut session: Session<TestSink>,
        outcome: Outcome,
        expected: Record,
        absent: Record,
    ) {
        let end = session.tick().0;
        let trace = session.recorder.take().unwrap().finish(end, outcome.into());
        assert!(trace.rows().iter().any(|row| row.event == expected));
        assert!(!trace.rows().iter().any(|row| row.event == absent));
        let mut bytes = Vec::new();
        trace.write(&mut bytes).unwrap();
        let audit = vt_audit::check(bytes.as_slice());
        assert_eq!(audit.verdict, vt_audit::Verdict::Inconclusive);
        assert_eq!(audit.code, "uncertain_write");
    }

    #[tokio::test(start_paused = true)]
    async fn failed_clear_flush_feeds_failure_without_receipt_or_retry() {
        let mut session = interruption(TestSink {
            fail_flush: true,
            ..TestSink::default()
        });
        begin_fault_capture(&mut session);
        assert_eq!(session.on_timer().await, Err(Outcome::ClearWriteFailed));
        assert_eq!(session.socket.attempts, 1);
        assert_eq!(session.summary.clear_writes, 0);
        assert_eq!(session.summary.engine_end, Some("clear_write_failed"));
        assert!(session.ready_at.is_none());
        assert!(session.clear_deadline.is_none());
        session.on_input(confirmation()).await.unwrap();
        assert_eq!(session.socket.attempts, 1);
        verify_uncertain_write(
            session,
            Outcome::ClearWriteFailed,
            Record::ClearWriteUnknown,
            Record::ClearWritten,
        );
    }

    #[tokio::test(start_paused = true)]
    async fn first_b_flush_failure_does_not_credit_a_b_start() {
        let mut session = interruption(TestSink::default());
        begin_fault_capture(&mut session);
        session.on_timer().await.unwrap();
        session.on_input(confirmation()).await.unwrap();
        tokio::time::advance(READY_DELAY).await;
        session.on_timer().await.unwrap();
        assert!(matches!(session.phase, Phase::SendingB));
        session.socket.fail_flush = true;
        assert_eq!(
            session.write_audio_or_marker().await,
            Err(Outcome::AudioWriteFailed)
        );
        session.drive(Event::Close).await.unwrap();
        assert_eq!(session.socket.attempts, 2);
        let report = serde_json::to_value(&session.summary).unwrap();
        assert!(report["order"].get("start_b").is_some());
        assert!(report["order"].get("first_b_written").is_none());
        assert_eq!(session.summary.b_frames, 0);
        assert_eq!(session.summary.b_starts, 0);
        verify_uncertain_write(
            session,
            Outcome::AudioWriteFailed,
            Record::BWriteUnknown,
            Record::FirstBWritten,
        );
    }

    #[tokio::test(start_paused = true)]
    async fn late_flush_keeps_planned_readiness_but_observes_it_at_current_tick() {
        let sink = TestSink {
            flush_delay: Some(Box::pin(tokio::time::sleep(Duration::from_millis(30)))),
            ..TestSink::default()
        };
        let mut session = interruption(sink);
        session.on_timer().await.unwrap(); // successful receipt at +30 ms or later
        session.on_timer().await.unwrap(); // readiness was planned at +20 ms
        assert!(matches!(session.phase, Phase::Interrupted));
        session.on_input(confirmation()).await.unwrap();
        assert!(matches!(session.phase, Phase::SendingB));
        let report = serde_json::to_value(&session.summary).unwrap();
        assert_eq!(report["ready_b_planned_us"], 20_000);
        assert!(report["observed_us"]["clear_written"].as_u64().unwrap() >= 30_000);
        assert!(
            report["observed_us"]["ready_b"].as_u64().unwrap()
                >= report["observed_us"]["clear_written"].as_u64().unwrap()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_clear_flush_is_bounded_and_is_never_retried() {
        let sink = TestSink {
            flush_delay: Some(Box::pin(tokio::time::sleep(Duration::from_secs(5)))),
            ..TestSink::default()
        };
        let mut session = interruption(sink);
        assert_eq!(session.on_timer().await, Err(Outcome::ClearWriteFailed));
        assert_eq!(session.socket.attempts, 1);
        assert_eq!(session.summary.clear_writes, 0);
        assert_eq!(session.summary.engine_end, Some("clear_write_failed"));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_writes_leave_subsequent_sessions_usable() {
        for _ in 0..16 {
            let sink = TestSink {
                flush_delay: Some(Box::pin(tokio::time::sleep(Duration::from_secs(5)))),
                ..TestSink::default()
            };
            let mut stalled = interruption(sink);
            begin_fault_capture(&mut stalled);
            assert_eq!(stalled.on_timer().await, Err(Outcome::ClearWriteFailed));
            assert_eq!(stalled.socket.attempts, 1);
            verify_uncertain_write(
                stalled,
                Outcome::ClearWriteFailed,
                Record::ClearWriteUnknown,
                Record::ClearWritten,
            );

            let mut healthy = interruption(TestSink::default());
            healthy.on_timer().await.unwrap();
            healthy.on_input(confirmation()).await.unwrap();
            tokio::time::advance(READY_DELAY).await;
            healthy.on_timer().await.unwrap();
            healthy.write_audio_or_marker().await.unwrap();
            assert_eq!(healthy.socket.attempts, 2);
            assert_eq!(healthy.summary.clear_writes, 1);
            assert_eq!(healthy.summary.b_starts, 1);
        }
    }
}
