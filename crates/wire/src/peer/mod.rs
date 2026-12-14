//! A local WebSocket client which acts as the stream peer of an external app.

mod diagnostics;
mod playout;

pub use diagnostics::AudioDiagnostics;

use std::{
    future::{Future, poll_fn},
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    net::TcpStream,
    time::{Instant, sleep_until, timeout},
};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, http::Uri, protocol::WebSocketConfig},
};
use vt_trace::peer::{End, Event, Evidence, Problem, Turn};

use crate::{
    audio::{CONTENT_TYPE, SAMPLE_RATE},
    protocol::MAX_FRAME_BYTES,
};
use diagnostics::Media;
use playout::Playout;

const STREAM: &str = "voicetrace-local-s1";
const A_TRIGGER: usize = 100;
const FRAME_SAMPLES: usize = 160;
const MAX_AUDIO_BYTES: usize = 8 * 1024;
const MAX_RX_FRAMES: usize = 2_048;
const CONNECT: Duration = Duration::from_secs(2);
const WRITE: Duration = Duration::from_millis(300);
const CLOSE: Duration = Duration::from_millis(500);
const STARTUP: Duration = Duration::from_secs(3);
const SESSION: Duration = Duration::from_secs(6);
const OBSERVE: Duration = Duration::from_millis(1_750);
const MEDIA_PERIOD: Duration = Duration::from_millis(20);
pub const MAX_ACK_DELAY_MS: u64 = 1_000;

type Socket = WebSocketStream<TcpStream>;
type Reader = SplitStream<Socket>;
type Writer = SplitSink<Socket, Message>;
type SendFuture = Pin<Box<dyn Future<Output = (Writer, bool)> + Send>>;

/// An explicit, numeric loopback WebSocket destination.
pub struct Target {
    address: SocketAddr,
    url: String,
}

impl Target {
    pub fn parse(url: &str) -> Result<Self, &'static str> {
        let error = "target must be a ws URL with an explicit numeric loopback address and port";
        if url.len() > 2_048 || url.contains(['?', '#']) {
            return Err(error);
        }
        let uri: Uri = url.parse().map_err(|_| error)?;
        if uri.scheme_str() != Some("ws") {
            return Err(error);
        }
        let address: SocketAddr = uri
            .authority()
            .ok_or(error)?
            .as_str()
            .parse()
            .map_err(|_| error)?;
        if !address.ip().is_loopback() || address.port() == 0 {
            return Err(error);
        }
        Ok(Self {
            address,
            url: url.to_owned(),
        })
    }
}

#[derive(Clone, Copy)]
pub struct Profile {
    pub fixture: bool,
    pub ack_delay: Option<Duration>,
}

#[derive(Clone, Copy)]
pub enum ObservationProfile {
    Single(Profile),
    Two([Option<Duration>; 2]),
}

impl ObservationProfile {
    fn fixture(self) -> bool {
        match self {
            Self::Single(profile) => profile.fixture,
            Self::Two(_) => true,
        }
    }

    fn delays(self) -> [Option<Duration>; 2] {
        match self {
            Self::Single(profile) => [profile.ack_delay, None],
            Self::Two(delays) => delays,
        }
    }
}

pub async fn observe(target: Target, profile: Profile) -> Evidence {
    observe_session(target, ObservationProfile::Single(profile), None).await
}

pub async fn observe_two(target: Target, delays: [Option<Duration>; 2]) -> Evidence {
    observe_session(target, ObservationProfile::Two(delays), None).await
}

/// Observe a local application with an optional metadata-only audio summary.
pub async fn observe_session(
    target: Target,
    mode: ObservationProfile,
    audio: Option<&mut AudioDiagnostics>,
) -> Evidence {
    let mut evidence = Evidence::new(mode.fixture());
    if mode
        .delays()
        .into_iter()
        .flatten()
        .any(|delay| delay > Duration::from_millis(MAX_ACK_DELAY_MS))
    {
        evidence.end = End::Limit;
        return evidence;
    }
    let Ok(Ok(stream)) = timeout(CONNECT, TcpStream::connect(target.address)).await else {
        return evidence;
    };
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_FRAME_BYTES))
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_write_buffer_size(256 * 1024);
    // The low-level client handshake uses only this already-connected socket.
    // An HTTP redirect is reported as a failed handshake and is never followed.
    let Ok(Ok((socket, _))) = timeout(
        CONNECT,
        client_async_with_config(target.url, stream, Some(config)),
    )
    .await
    else {
        evidence.end = End::HandshakeFailed;
        return evidence;
    };

    let (writer, mut reader) = socket.split();
    let mut state = Session::new(mode, evidence, Instant::now());
    state.audio = audio;
    let end = converse(writer, &mut reader, &mut state).await;
    state.evidence.end = end;
    state.evidence
}

#[derive(Clone, Copy)]
enum Role {
    Start,
    Media,
    Ack(u8),
    Marker(u32),
}

struct Outbound {
    role: Role,
    message: Message,
}

impl Outbound {
    fn json(role: Role, text: serde_json::Value) -> Self {
        Self {
            role,
            message: Message::text(text.to_string()),
        }
    }
}

struct Sending {
    role: Role,
    started: bool,
    task: SendFuture,
}

impl Sending {
    fn new(mut writer: Writer, send: Outbound) -> Self {
        Self {
            role: send.role,
            started: false,
            task: Box::pin(async move {
                let sent = matches!(timeout(WRITE, writer.send(send.message)).await, Ok(Ok(())));
                (writer, sent)
            }),
        }
    }

    fn poll(&mut self, cx: &mut Context<'_>, state: &mut Session<'_>) -> Poll<(Writer, bool)> {
        if !self.started {
            self.started = true;
            if matches!(self.role, Role::Ack(_)) {
                state.record(Instant::now(), Event::AckBegin);
            }
        }
        self.task.as_mut().poll(cx)
    }
}

async fn converse(writer: Writer, reader: &mut Reader, state: &mut Session<'_>) -> End {
    let mut writer = Some(writer);
    let mut sending: Option<Sending> = None;
    let mut received = 0;
    let end = loop {
        let now = Instant::now();
        if state.evidence.dropped() != 0 || received >= MAX_RX_FRAMES {
            break End::Limit;
        }
        if let Some(end) = state.expired(now) {
            break if end == End::WindowComplete && sending.is_some() {
                End::WriteFailed
            } else {
                end
            };
        }
        if writer.is_some()
            && let Some(send) = state.next_send(now)
        {
            sending = Some(Sending::new(writer.take().expect("idle writer"), send));
        }
        let wake = state.wake(writer.is_some());
        let has_write = sending.is_some();
        tokio::select! {
            biased;
            _ = sleep_until(wake) => {}
            // Already-readable traffic wins over send progress. Audio received
            // during a pending ack send is therefore visible as overlap.
            message = reader.next() => {
                received += 1;
                let now = Instant::now();
                if let Some(end) = state.expired(now) {
                    break if end == End::WindowComplete && sending.is_some() { End::WriteFailed } else { end };
                }
                match message {
                    Some(Ok(Message::Text(text))) => {
                        if let Err(end) = state.receive(now, &text) { break end; }
                    }
                    Some(Ok(Message::Close(_))) => {
                        state.record(now, Event::PeerClosed);
                        break End::Disconnected;
                    }
                    Some(Ok(Message::Binary(_))) => state.problem(now, Problem::InvalidMessage),
                    Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                    Some(Err(_)) => break End::ReadFailed,
                    None => break End::Disconnected,
                }
            }
            (sink, sent) = poll_fn(|cx| sending.as_mut().expect("pending write").poll(cx, state)), if has_write => {
                writer = Some(sink);
                let role = sending.take().expect("pending write").role;
                if !sent {
                    if matches!(role, Role::Ack(_)) {
                        state.record(Instant::now(), Event::AckFailed);
                    }
                    break End::WriteFailed;
                }
                state.sent(Instant::now(), role);
            }
        }
    };

    if let Some(mut writer) = writer {
        if end == End::Disconnected {
            let _ = timeout(CLOSE, writer.flush()).await;
        } else {
            let clean = timeout(CLOSE, close_peer(&mut writer, reader)).await;
            if matches!(clean, Ok(true)) {
                state.record(Instant::now(), Event::PeerClosed);
            } else if end == End::WindowComplete {
                return End::CloseFailed;
            }
        }
    }
    end
}

async fn close_peer(writer: &mut Writer, reader: &mut Reader) -> bool {
    if writer.send(Message::Close(None)).await.is_err() {
        return false;
    }
    // Remaining inbound traffic is outside the observation window.
    for _ in 0..MAX_RX_FRAMES {
        match reader.next().await {
            Some(Ok(Message::Close(_))) => return true,
            Some(Ok(_)) => {}
            _ => return false,
        }
    }
    false
}

struct PendingClear {
    cycle: u8,
    send_at: Option<Instant>,
}

struct Session<'a> {
    audio: Option<&'a mut AudioDiagnostics>,
    mode: ObservationProfile,
    evidence: Evidence,
    origin: Instant,
    playout: Playout,
    start_queued: bool,
    a_seen: usize,
    media_armed: bool,
    media_at: Option<Instant>,
    media_seq: u64,
    observation_end: Option<Instant>,
    clears: u8,
    pending: Option<PendingClear>,
    ambiguous: bool,
}

impl Session<'_> {
    fn new(mode: ObservationProfile, evidence: Evidence, origin: Instant) -> Self {
        Self {
            audio: None,
            mode,
            evidence,
            origin,
            playout: Playout::new(origin),
            start_queued: false,
            a_seen: 0,
            media_armed: false,
            media_at: None,
            media_seq: 0,
            observation_end: None,
            clears: 0,
            pending: None,
            ambiguous: false,
        }
    }

    fn tick(&self, now: Instant) -> u64 {
        now.duration_since(self.origin).as_micros() as u64
    }

    fn record(&mut self, now: Instant, event: Event) {
        self.evidence.observe(self.tick(now), event);
    }

    fn problem(&mut self, now: Instant, problem: Problem) {
        self.record(now, Event::ProtocolError { problem });
    }

    fn expired(&self, now: Instant) -> Option<End> {
        if now >= self.origin + SESSION {
            Some(End::SessionTimeout)
        } else if let Some(end) = self.observation_end {
            (now >= end).then_some(End::WindowComplete)
        } else {
            (now >= self.origin + STARTUP).then_some(End::StartupTimeout)
        }
    }

    fn wake(&self, idle_writer: bool) -> Instant {
        let end = self
            .observation_end
            .unwrap_or(self.origin + STARTUP)
            .min(self.origin + SESSION);
        if idle_writer {
            [
                self.media_at,
                self.pending.as_ref().and_then(|clear| clear.send_at),
                self.playout.next_due(),
            ]
            .into_iter()
            .flatten()
            .fold(end, Instant::min)
        } else {
            end
        }
    }

    fn next_send(&mut self, now: Instant) -> Option<Outbound> {
        if !self.start_queued {
            self.start_queued = true;
            return Some(Outbound::json(
                Role::Start,
                json!({
                    "event":"start", "sequenceNumber":0, "start":{
                        "streamId":STREAM, "callId":"synthetic-call", "accountId":"0",
                        "tracks":["inbound"], "mediaFormat":{"encoding":CONTENT_TYPE,"sampleRate":SAMPLE_RATE},
                    }, "extra_headers":"{}",
                }),
            ));
        }
        if let Some(clear) = self.pending.as_mut()
            && clear.send_at.is_some_and(|at| at <= now)
        {
            clear.send_at = None;
            return Some(Outbound::json(
                Role::Ack(clear.cycle),
                json!({"event":"clearedAudio","streamId":STREAM}),
            ));
        }
        if let Some(marker) = self.playout.ready(now) {
            return Some(Outbound::json(
                Role::Marker(marker.alias),
                json!({"event":"playedStream","name":marker.name}),
            ));
        }
        if self.media_at.is_some_and(|at| at <= now) {
            self.media_at = None;
            self.media_seq += 1;
            return Some(Outbound::json(
                Role::Media,
                json!({
                    "event":"media","sequenceNumber":self.media_seq,"streamId":STREAM,
                    "media":{"track":"inbound","timestamp":(self.tick(now) / 1_000).to_string(),
                        "chunk":self.media_seq,"payload":STANDARD.encode([0xff;FRAME_SAMPLES])},
                }),
            ));
        }
        None
    }

    fn arm_media(&mut self, now: Instant) {
        if !self.media_armed {
            self.media_armed = true;
            self.media_at = Some(now);
        }
    }

    fn sent(&mut self, now: Instant, role: Role) {
        match role {
            Role::Start => {
                self.record(now, Event::StartSent);
                if !self.mode.fixture() {
                    self.arm_media(now);
                }
            }
            Role::Media => {
                if self.observation_end.is_none() {
                    self.record(now, Event::MediaTrigger);
                    self.observation_end = Some(now + OBSERVE);
                }
                self.media_at = Some(now + MEDIA_PERIOD);
            }
            Role::Ack(cycle) => {
                debug_assert_eq!(self.pending.as_ref().map(|clear| clear.cycle), Some(cycle));
                self.record(now, Event::AckDone);
                self.pending = None;
            }
            Role::Marker(marker) => self.record(now, Event::MarkerSent { marker }),
        }
    }

    fn receive_clear(&mut self, now: Instant) -> Result<(), End> {
        let overlap = self.pending.is_some()
            || (matches!(self.mode, ObservationProfile::Single(_)) && self.clears != 0);
        self.record(
            now,
            if overlap {
                Event::AdditionalClearRx
            } else {
                Event::ClearRx
            },
        );
        for marker in self.playout.clear(now) {
            self.record(now, Event::MarkerCancelled { marker });
        }
        if overlap {
            self.ambiguous = true;
        } else if self.ambiguous || self.clears == 2 {
            return Err(End::Limit);
        } else {
            let send_at = self.mode.delays()[usize::from(self.clears)].map(|delay| now + delay);
            self.clears += 1;
            self.pending = Some(PendingClear {
                cycle: self.clears,
                send_at,
            });
        }
        Ok(())
    }

    fn accepts_stream(&mut self, now: Instant, stream: Option<&str>) -> bool {
        match stream {
            Some(STREAM) => true,
            Some(_) => {
                self.problem(now, Problem::WrongStreamId);
                false
            }
            None => {
                self.problem(now, Problem::MissingStreamId);
                false
            }
        }
    }

    fn receive(&mut self, now: Instant, text: &str) -> Result<(), End> {
        let Ok(message) = serde_json::from_str(text) else {
            self.problem(now, Problem::InvalidMessage);
            return Ok(());
        };
        match message {
            Application::PlayAudio { stream_id, media } => {
                let valid = self.accepts_stream(now, stream_id.as_deref());
                let decoded = media.decode();
                if let Some(audio) = self.audio.as_deref_mut() {
                    audio.observe(decoded.as_deref());
                }
                let Ok(bytes) = decoded else {
                    self.problem(now, Problem::InvalidAudio);
                    return Ok(());
                };
                let turn = classify(self.mode, &bytes);
                self.record(
                    now,
                    Event::AudioRx {
                        turn,
                        bytes: bytes.len(),
                    },
                );
                if valid {
                    self.playout.audio(now, bytes.len());
                }
                // Even malformed envelopes can carry the fixture's tags.
                // Diagnostic counting cannot authorize playback or an ack.
                if turn == Turn::A {
                    self.a_seen += 1;
                    if self.a_seen == A_TRIGGER {
                        self.arm_media(now);
                    }
                }
            }
            Application::Checkpoint { stream_id, name } => {
                if !self.accepts_stream(now, stream_id.as_deref()) {
                    return Ok(());
                }
                if name.trim().is_empty() || name.len() > 256 {
                    self.problem(now, Problem::InvalidMarker);
                    return Ok(());
                }
                let (marker, due) = self.playout.checkpoint(now, name).ok_or(End::Limit)?;
                self.record(
                    now,
                    Event::CheckpointRx {
                        marker,
                        earliest_send_us: self.tick(due),
                    },
                );
            }
            Application::ClearAudio { stream_id } => {
                if !self.accepts_stream(now, stream_id.as_deref()) {
                    return Ok(());
                }
                self.receive_clear(now)?;
            }
            Application::Stop { stream_id } if self.accepts_stream(now, stream_id.as_deref()) => {
                self.record(now, Event::ApplicationStop);
                return Err(End::ApplicationStop);
            }
            Application::Stop { .. } => {}
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Application {
    PlayAudio {
        stream_id: Option<String>,
        media: Media,
    },
    Checkpoint {
        stream_id: Option<String>,
        name: String,
    },
    ClearAudio {
        stream_id: Option<String>,
    },
    Stop {
        stream_id: Option<String>,
    },
}

fn classify(mode: ObservationProfile, bytes: &[u8]) -> Turn {
    if !mode.fixture() || bytes.len() != FRAME_SAMPLES {
        Turn::Unknown
    } else if bytes.iter().all(|&byte| byte == 0xde) {
        Turn::A
    } else if bytes.iter().all(|&byte| byte == 0x5e) {
        Turn::B
    } else if matches!(mode, ObservationProfile::Two(_)) && bytes.iter().all(|&byte| byte == 0x3c) {
        Turn::C
    } else {
        Turn::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use tokio_tungstenite::accept_async;

    #[test]
    fn target_requires_explicit_numeric_loopback_without_url_extras() {
        assert!(Target::parse("ws://127.0.0.3:4567/media").is_ok());
        assert!(Target::parse("ws://[::1]:4567/media").is_ok());
        for target in [
            "ws://127.0.0.1:0/media",
            "ws://localhost:4567/media",
            "ws://[::]:4567/media",
            "ws://6432130706433:4567/media",
            "ws://[::ffff:127.0.0.1]:4567/media",
            "ws://127.0.0.1:4567/media#secret",
            "ws://127.0.0.1:4567/media?secret",
            "ws://name@127.0.0.1:4567/media",
            "wss://127.0.0.1:4567/media",
        ] {
            assert!(Target::parse(target).is_err());
        }
    }

    #[test]
    fn wire_timestamp_floors_microseconds_to_milliseconds() {
        let origin = Instant::now();
        let profile = Profile {
            fixture: false,
            ack_delay: None,
        };
        let mut session = Session::new(
            ObservationProfile::Single(profile),
            Evidence::new(false),
            origin,
        );
        session.next_send(origin).unwrap();
        let now = origin + Duration::from_micros(20_123);
        session.arm_media(now);
        let media = session.next_send(now).unwrap().message;
        let value: serde_json::Value = serde_json::from_str(media.to_text().unwrap()).unwrap();
        assert_eq!(value["media"]["timestamp"], "20");
        assert_eq!(session.tick(now), 20_123);
    }

    #[test]
    fn only_complete_fixture_frames_have_turn_labels() {
        let generic = ObservationProfile::Single(Profile {
            fixture: false,
            ack_delay: None,
        });
        let single = ObservationProfile::Single(Profile {
            fixture: true,
            ack_delay: None,
        });
        let two = ObservationProfile::Two([None, None]);
        assert_eq!(classify(single, &[0x3c; 160]), Turn::Unknown);
        assert_eq!(classify(two, &[0x3c; 159]), Turn::Unknown);
        assert_eq!(classify(two, &[0x3c; 160]), Turn::C);
        assert_eq!(classify(generic, &[0xde; 160]), Turn::Unknown);
        assert_eq!(classify(single, &[0xde; 159]), Turn::Unknown);
        assert_eq!(classify(single, &[0xde; 161]), Turn::Unknown);
        assert_eq!(classify(single, &[0xde; 160]), Turn::A);
        assert_eq!(classify(single, &[0x5e; 160]), Turn::B);
        assert_eq!(classify(single, &[0; 160]), Turn::Unknown);
    }

    #[test]
    fn a_clear_received_during_a_pending_ack_write_cannot_arm_a_second_ack() {
        let origin = Instant::now();
        let mut session = Session::new(
            ObservationProfile::Two([Some(Duration::ZERO); 2]),
            Evidence::new(true),
            origin,
        );
        assert!(matches!(
            session.next_send(origin).unwrap().role,
            Role::Start
        ));
        session.receive_clear(origin).unwrap();
        let ack = session.next_send(origin).unwrap();
        assert!(matches!(ack.role, Role::Ack(1)));
        let mut sending = Sending {
            role: ack.role,
            started: false,
            task: Box::pin(std::future::pending()),
        };
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(sending.poll(&mut cx, &mut session).is_pending());
        let later = Instant::now();
        session.receive_clear(later).unwrap();
        assert!(sending.poll(&mut cx, &mut session).is_pending());
        assert_eq!(session.clears, 1);
        assert!(session.next_send(later).is_none());
        assert_eq!(
            session
                .evidence
                .rows()
                .iter()
                .map(|row| row.event)
                .collect::<Vec<_>>(),
            [Event::ClearRx, Event::AckBegin, Event::AdditionalClearRx]
        );
        session.sent(Instant::now(), ack.role);
        assert!(session.pending.is_none());
        assert!(session.next_send(Instant::now()).is_none());
    }

    #[test]
    fn invalid_or_missing_streams_do_not_schedule_ack_or_playout() {
        let origin = Instant::now();
        let profile = Profile {
            fixture: true,
            ack_delay: Some(Duration::ZERO),
        };
        let mut session = Session::new(
            ObservationProfile::Single(profile),
            Evidence::new(true),
            origin,
        );
        for text in [
            r#"{"event":"clearAudio"}"#.to_owned(),
            r#"{"event":"clearAudio","streamId":"wrong"}"#.to_owned(),
            r#"{"event":"playAudio","streamId":"voicetrace-local-s1","media":{"contentType":"audio/x-mulaw","sampleRate":8000,"payload":"!!!"}}"#.to_owned(),
            r#"{"event":"playAudio","streamId":"voicetrace-local-s1","media":{"contentType":"audio/x-mulaw","sampleRate":16000,"payload":"/w=="}}"#.to_owned(),
        ] {
            session.receive(origin, &text).unwrap();
        }
        assert!(session.pending.is_none());
        assert!(session.playout.next_due().is_none());
        let problems: Vec<_> = session
            .evidence
            .rows()
            .iter()
            .filter_map(|row| match row.event {
                Event::ProtocolError { problem } => Some(problem),
                _ => None,
            })
            .collect();
        assert_eq!(
            problems,
            [
                Problem::MissingStreamId,
                Problem::WrongStreamId,
                Problem::InvalidAudio,
                Problem::InvalidAudio
            ]
        );
        let oversized = Media {
            content_type: CONTENT_TYPE.into(),
            sample_rate: SAMPLE_RATE,
            payload: STANDARD.encode(vec![0xff; MAX_AUDIO_BYTES + 1]),
        };
        assert!(oversized.decode().is_err());
    }

    #[tokio::test]
    async fn redirect_is_rejected_without_connecting_to_the_location() {
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = first.local_addr().unwrap();
        let location = second.local_addr().unwrap();
        let stub = async {
            let (mut stream, _) = first.accept().await.unwrap();
            let mut request = [0; 2048];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            stream.write_all(format!(
                "HTTP/1.1 302 Found\r\nLocation: ws://{location}/media\r\nContent-Length: 0\r\n\r\n"
            ).as_bytes()).await.unwrap();
        };
        let (_, evidence) = tokio::join!(
            stub,
            observe(
                Target::parse(&format!("ws://{address}/media")).unwrap(),
                Profile {
                    fixture: false,
                    ack_delay: None
                }
            )
        );
        assert_eq!(evidence.end, End::HandshakeFailed);
        assert!(evidence.rows().is_empty());
        assert!(
            timeout(Duration::from_millis(50), second.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn oversized_websocket_frame_cannot_produce_a_pass() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let stub = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            assert!(socket.next().await.unwrap().unwrap().is_text());
            socket
                .send(Message::text("x".repeat(MAX_FRAME_BYTES + 1)))
                .await
                .unwrap();
        };
        let (_, evidence) = tokio::join!(
            stub,
            observe(
                Target::parse(&format!("ws://{address}/media")).unwrap(),
                Profile {
                    fixture: true,
                    ack_delay: None
                }
            )
        );
        assert_eq!(evidence.end, End::ReadFailed);
        assert_eq!(
            vt_audit::peer::evaluate(&evidence).verdict,
            vt_audit::Verdict::Inconclusive
        );
    }
}
