use std::{
    future::Future,
    io,
    net::SocketAddr,
    num::NonZeroU64,
    time::{Duration, Instant as WallInstant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::advance,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};
use vt_trace::{Event as Record, Outcome as TraceOutcome, Recorder, Source, Trace};
use vt_wire::{Capture, serve, serve_once_captured};

const ID: &str = "fake-private-stream";
const PAYLOAD: &str = "YWJjZGVmZw==";

type Peer = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Service {
    addr: SocketAddr,
    task: JoinHandle<io::Result<Option<Capture>>>,
}

impl Service {
    async fn start(once: bool) -> Self {
        Self::launch(once, false).await
    }

    async fn captured() -> Self {
        Self::launch(true, true).await
    }

    async fn launch(once: bool, capture: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        Self {
            addr,
            task: tokio::spawn(async move {
                if capture {
                    serve_once_captured(listener).await.map(Some)
                } else {
                    serve(listener, once).await.map(|result| {
                        result.map(|summary| Capture {
                            summary,
                            trace: None,
                        })
                    })
                }
            }),
        }
    }

    async fn peer(&self) -> Peer {
        connect_async(format!("ws://{}/media", self.addr))
            .await
            .unwrap()
            .0
    }

    async fn summary(self) -> Value {
        self.evidence().await.0
    }

    async fn evidence(mut self) -> (Value, Option<Trace>) {
        let evidence = (&mut self.task).await.unwrap().unwrap().unwrap();
        (
            serde_json::to_value(evidence.summary).unwrap(),
            evidence.trace,
        )
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// Paused Tokio time should move only when the scripted peer advances it.
// Yielding keeps the runtime from auto-advancing while loopback I/O is pending.
// The real-time watchdog bounds failed reads as well as failed assertions.
async fn bounded(test: impl Future<Output = ()>) {
    let end = WallInstant::now() + Duration::from_secs(5);
    tokio::select! {
        () = test => {}
        () = async {
            while WallInstant::now() < end {
                tokio::task::yield_now().await;
            }
        } => panic!("loopback test exceeded five seconds of real time"),
    }
}

fn start(rate: u32) -> Value {
    json!({
        "event": "start", "sequenceNumber": 0,
        "start": {"callId": "fake-private-call", "accountId": "fake-private-account",
            "streamId": ID, "tracks": ["inbound"],
            "mediaFormat": {"encoding": "audio/x-mulaw", "sampleRate": rate}},
        "extra_headers": "fake-private-header",
    })
}

fn media(payload: &str) -> Value {
    json!({"event": "media", "sequenceNumber": 1, "streamId": ID,
        "media": {"track": "inbound", "timestamp": "987654321", "chunk": 1, "payload": payload}})
}

fn marker(name: &str) -> Value {
    json!({"event": "playedStream", "name": name})
}

fn ack(stream: &str) -> Value {
    json!({"event": "clearedAudio", "streamId": stream})
}

async fn send(peer: &mut Peer, data: Value) {
    peer.send(Message::Text(data.to_string().into()))
        .await
        .unwrap();
}

async fn command(peer: &mut Peer) -> Value {
    let message = peer.next().await.unwrap().unwrap();
    assert!(
        message.is_text(),
        "expected an application command, got a control frame"
    );
    let value: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(value["streamId"], ID);
    value
}

async fn audio_and_marker(peer: &mut Peer, frames: usize, codeword: u8, name: &str) {
    for _ in 0..frames {
        let value = command(peer).await;
        assert_eq!(value["event"], "playAudio");
        assert_eq!(value["media"]["contentType"], "audio/x-mulaw");
        assert_eq!(value["media"]["sampleRate"], 8000);
        let payload = value["media"]["payload"].as_str().unwrap();
        assert_eq!(payload.len(), 216);
        assert!(payload.ends_with("=="));
        assert_eq!(STANDARD.decode(payload).unwrap(), [codeword; 160]);
    }
    let marker = command(peer).await;
    assert_eq!(marker["event"], "checkpoint");
    assert_eq!(marker["name"], name);
}

async fn queued_a(peer: &mut Peer) {
    send(peer, start(8000)).await;
    send(peer, media(PAYLOAD)).await;
    audio_and_marker(peer, 40, 0xfe, "a1").await;
}

async fn clear(peer: &mut Peer) {
    advance(Duration::from_millis(200)).await;
    assert_eq!(command(peer).await["event"], "clearAudio");
}

async fn no_application_data(peer: &mut Peer) {
    // The server's pong orders the check after pending input and scheduled work.
    // An early B (or premature stop) must appear before the pong and fail here.
    peer.send(Message::Ping(b"barrier".as_slice().into()))
        .await
        .unwrap();
    assert!(
        matches!(peer.next().await.unwrap().unwrap(), Message::Pong(data) if data.as_ref() == b"barrier"),
        "application frame reached the socket before the pong barrier",
    );
}

async fn close(peer: &mut Peer) {
    peer.send(Message::Close(Some(CloseFrame {
        code: CloseCode::Normal,
        reason: "".into(),
    })))
    .await
    .unwrap();
    assert!(peer.next().await.unwrap().unwrap().is_close());
}

async fn finish(peer: &mut Peer) {
    send(peer, marker("b1")).await;
    assert_eq!(command(peer).await["event"], "stop");
    close(peer).await;
}

fn index(summary: &Value, key: &str) -> u64 {
    summary["order"][key].as_u64().unwrap()
}

fn check_complete(summary: &Value) {
    assert_eq!(summary["outcome"], "completed");
    for (key, count) in [
        ("a_frames", 40),
        ("b_frames", 20),
        ("clear_writes", 1),
        ("b_starts", 1),
        ("timeouts", 0),
    ] {
        assert_eq!(summary[key], count, "{key}");
    }
    for chain in [
        ["clear_written", "clear_ack", "start_b", "first_b_written"],
        ["b1_written", "b1_played", "stop_written", "peer_closed"],
    ] {
        assert!(
            chain
                .windows(2)
                .all(|pair| index(summary, pair[0]) < index(summary, pair[1]))
        );
    }
}

fn verify_trace(trace: Trace, summary: &Value, expected: &str) -> Trace {
    let mut bytes = Vec::new();
    trace.write(&mut bytes).unwrap();
    let audit = vt_audit::check(bytes.as_slice());
    assert_eq!(
        (audit.verdict, audit.code),
        (vt_audit::Verdict::Pass, expected)
    );
    assert_eq!(audit.source, Some(Source::Loopback));
    assert_eq!(
        serde_json::to_value(audit.session_outcome).unwrap(),
        summary["outcome"]
    );
    let parsed = vt_trace::read(bytes.as_slice()).unwrap();
    for (event, key) in [
        (Record::ClearWritten, "clear_written"),
        (Record::FirstBWritten, "first_b_written"),
    ] {
        let row = parsed.rows().iter().find(|row| row.event == event);
        assert_eq!(row.map(|row| row.us), summary["observed_us"][key].as_u64());
    }
    parsed
}

fn verify_synthetic_early_mutation(trace: &Trace) {
    // Reorder a copy, labelled synthetic, and rehash through the recorder.
    let mut modified = Recorder::new(Source::Synthetic, NonZeroU64::MIN, 256);
    let ready = trace
        .rows()
        .iter()
        .find(|row| row.event == Record::ReadyB)
        .unwrap()
        .us;
    let ack = trace
        .rows()
        .iter()
        .find(|row| row.event == Record::ClearAckRx)
        .unwrap()
        .us;
    let mut end = 0;
    for row in trace.rows() {
        match row.event {
            Record::ClearAckRx => {}
            Record::StartB => modified.observe(ready, Record::StartB),
            Record::FirstBWritten => {
                modified.observe(ready, Record::FirstBWritten);
                modified.observe(ack, Record::ClearAckRx);
            }
            Record::SessionEnd => end = row.us,
            event => modified.observe(row.us, event),
        }
    }
    let mut bytes = Vec::new();
    modified
        .finish(end, TraceOutcome::Completed)
        .write(&mut bytes)
        .unwrap();
    let audit = vt_audit::check(bytes.as_slice());
    assert_eq!(
        (audit.verdict, audit.code, audit.source),
        (
            vt_audit::Verdict::Fail,
            "early_write",
            Some(Source::Synthetic)
        )
    );
    assert_eq!(audit.early_by_us, Some(60_000));
}

#[tokio::test(start_paused = true)]
async fn fast_ack_queues_exact_audio_and_completes_after_clean_close() {
    bounded(async {
        let service = Service::start(true).await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        send(&mut peer, marker("a1")).await;
        no_application_data(&mut peer).await;
        clear(&mut peer).await;
        send(&mut peer, ack(ID)).await;
        no_application_data(&mut peer).await;
        advance(Duration::from_millis(20)).await;
        audio_and_marker(&mut peer, 20, 0x7e, "b1").await;
        finish(&mut peer).await;
        let summary = service.summary().await;
        check_complete(&summary);
        assert_eq!(summary["a1_seen_before_interrupt"], true);
        assert!(index(&summary, "clear_ack") < index(&summary, "ready_b"));
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn delayed_ack_has_no_b_after_readiness_until_valid_confirmation() {
    bounded(async {
        let service = Service::captured().await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        clear(&mut peer).await;
        advance(Duration::from_millis(80)).await;
        no_application_data(&mut peer).await;
        send(&mut peer, ack(ID)).await;
        audio_and_marker(&mut peer, 20, 0x7e, "b1").await;
        finish(&mut peer).await;
        let (summary, trace) = service.evidence().await;
        verify_trace(trace.unwrap(), &summary, "normal_release");
        check_complete(&summary);
        assert!(index(&summary, "ready_b") < index(&summary, "clear_ack"));
        assert_eq!(summary["observed_us"]["clear_ack"], 280_000);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn delayed_ack_keeps_b_off_socket_for_sixty_ms_after_observed_readiness() {
    bounded(async {
        let service = Service::captured().await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        clear(&mut peer).await;
        advance(Duration::from_millis(20)).await;
        no_application_data(&mut peer).await;
        advance(Duration::from_millis(60)).await;
        no_application_data(&mut peer).await;
        send(&mut peer, ack(ID)).await;
        audio_and_marker(&mut peer, 20, 0x7e, "b1").await;
        finish(&mut peer).await;
        let (summary, trace) = service.evidence().await;
        let trace = verify_trace(trace.unwrap(), &summary, "normal_release");
        check_complete(&summary);
        assert!(index(&summary, "ready_b") < index(&summary, "clear_ack"));
        let ready = summary["observed_us"]["ready_b"].as_u64().unwrap();
        let ack = summary["observed_us"]["clear_ack"].as_u64().unwrap();
        assert_eq!((ready, ack, ack - ready), (220_000, 280_000, 60_000));
        assert!(index(&summary, "clear_ack") < index(&summary, "first_b_written"));
        verify_synthetic_early_mutation(&trace);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn silent_peer_hits_one_engine_timeout_with_no_b() {
    bounded(async {
        let service = Service::captured().await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        clear(&mut peer).await;
        // The peer remains connected and sends nothing after clear.
        advance(Duration::from_millis(120)).await;
        assert!(peer.next().await.unwrap().unwrap().is_close());
        let (summary, trace) = service.evidence().await;
        verify_trace(trace.unwrap(), &summary, "safe_hold");
        assert_eq!(summary["outcome"], "clear_timeout");
        assert_eq!(summary["engine_end"], "clear_timeout");
        assert_eq!(summary["timeouts"], 1);
        assert_eq!(summary["b_frames"], 0);
        assert_eq!(summary["b_starts"], 0);
        assert_eq!(summary["observed_us"]["clear_timeout"], 320_000);
        assert!(summary["order"].get("clear_ack").is_none());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn stale_and_duplicate_frames_cannot_release_or_complete_b() {
    bounded(async {
        let service = Service::captured().await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        send(&mut peer, ack(ID)).await; // unsolicited: no clear written yet
        no_application_data(&mut peer).await;
        clear(&mut peer).await;
        send(&mut peer, ack("different-stream")).await;
        send(&mut peer, marker("a1")).await;
        send(&mut peer, marker("b1")).await;
        send(&mut peer, marker("unrecognized")).await;
        advance(Duration::from_millis(40)).await;
        no_application_data(&mut peer).await;
        send(&mut peer, ack(ID)).await;
        send(&mut peer, ack(ID)).await;
        audio_and_marker(&mut peer, 20, 0x7e, "b1").await;
        send(
            &mut peer,
            json!({"event": "playedStream", "name": "b1", "streamId": "other"}),
        )
        .await;
        no_application_data(&mut peer).await;
        send(&mut peer, marker("b1")).await;
        send(&mut peer, marker("b1")).await;
        assert_eq!(command(&mut peer).await["event"], "stop");
        close(&mut peer).await; // a second stop would appear before the close
        let (summary, trace) = service.evidence().await;
        let trace = verify_trace(trace.unwrap(), &summary, "normal_release");
        check_complete(&summary);
        assert_eq!(
            trace
                .rows()
                .iter()
                .filter(|row| row.event == Record::ClearAckRx)
                .count(),
            3
        );
        for kind in [
            Record::OtherStreamAckRx,
            Record::StaleA1,
            Record::IgnoredMarker,
        ] {
            assert!(trace.rows().iter().any(|row| row.event == kind));
        }
        let first_ack = trace
            .rows()
            .iter()
            .find(|row| row.event == Record::ClearAckRx)
            .unwrap();
        let clear = trace
            .rows()
            .iter()
            .find(|row| row.event == Record::ClearWritten)
            .unwrap();
        assert!(first_ack.seq < clear.seq);
        assert_eq!(summary["a1_seen_before_interrupt"], false);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn ack_observed_at_the_exact_deadline_cannot_reopen_the_gate() {
    bounded(async {
        let service = Service::start(true).await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        clear(&mut peer).await;
        advance(Duration::from_millis(120)).await;
        let _ = peer.send(Message::Text(ack(ID).to_string().into())).await;
        assert!(peer.next().await.unwrap().unwrap().is_close());
        let summary = service.summary().await;
        assert_eq!(summary["outcome"], "clear_timeout");
        assert_eq!(summary["b_frames"], 0);
        assert_eq!(summary["timeouts"], 1);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn close_during_clear_and_before_b1_are_incomplete() {
    bounded(async {
        for after_b in [false, true] {
            let service = Service::start(true).await;
            let mut peer = service.peer().await;
            queued_a(&mut peer).await;
            clear(&mut peer).await;
            if after_b {
                send(&mut peer, ack(ID)).await;
                no_application_data(&mut peer).await;
                advance(Duration::from_millis(20)).await;
                audio_and_marker(&mut peer, 20, 0x7e, "b1").await;
            }
            close(&mut peer).await;
            let summary = service.summary().await;
            assert_eq!(summary["outcome"], "disconnected");
            assert_eq!(summary["engine_end"], "closed");
            assert_eq!(summary["b_frames"], if after_b { 20 } else { 0 });
            assert!(summary["order"].get("stop_written").is_none());
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn missing_b1_has_distinct_timeout_after_all_b_frames() {
    bounded(async {
        let service = Service::start(true).await;
        let mut peer = service.peer().await;
        queued_a(&mut peer).await;
        clear(&mut peer).await;
        send(&mut peer, ack(ID)).await;
        advance(Duration::from_millis(20)).await;
        audio_and_marker(&mut peer, 20, 0x7e, "b1").await;
        advance(Duration::from_secs(1)).await;
        assert!(peer.next().await.unwrap().unwrap().is_close());
        let summary = service.summary().await;
        assert_eq!(summary["outcome"], "marker_timeout");
        assert_eq!(summary["b_frames"], 20);
        assert_eq!(summary["timeouts"], 0);
        assert!(summary["order"].get("stop_written").is_none());
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn invalid_wire_frames_terminate_safely() {
    bounded(async {
        let text = |value: Value| Message::Text(value.to_string().into());
        for (first_start, frame, outcome, error) in [
            (
                false,
                text(media(PAYLOAD)),
                "invalid_input",
                Some("expected_start"),
            ),
            (
                true,
                text(start(8000)),
                "invalid_input",
                Some("duplicate_start"),
            ),
            (
                false,
                text(start(16000)),
                "invalid_input",
                Some("unsupported_format"),
            ),
            (
                false,
                Message::text("{"),
                "invalid_input",
                Some("malformed_text"),
            ),
            (
                true,
                text(media("bad%%")),
                "invalid_input",
                Some("invalid_audio"),
            ),
            (
                true,
                text(media("")),
                "invalid_input",
                Some("invalid_audio"),
            ),
            (
                true,
                text(media(&"A".repeat(12000))),
                "invalid_input",
                Some("invalid_audio"),
            ),
            (
                false,
                Message::binary(vec![0; 1]),
                "invalid_input",
                Some("binary_frame"),
            ),
            (
                true,
                Message::text("x".repeat(65537)),
                "socket_read_failed",
                None,
            ),
        ] {
            let service = Service::start(true).await;
            let mut peer = service.peer().await;
            if first_start {
                send(&mut peer, start(8000)).await;
            }
            peer.send(frame).await.unwrap();
            if let Some(Ok(frame)) = peer.next().await {
                assert!(frame.is_close());
            }
            let summary = service.summary().await;
            assert_eq!(summary["outcome"], outcome);
            assert_eq!(summary["protocol_error"].as_str(), error);
            assert_eq!(summary["a_frames"], 0);
            assert_eq!(summary["b_frames"], 0);
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn reconnect_with_same_wire_id_has_its_own_clear_and_timer() {
    bounded(async {
        let service = Service::start(false).await;
        let mut first = service.peer().await;
        queued_a(&mut first).await;
        clear(&mut first).await;
        close(&mut first).await;
        let mut second = service.peer().await;
        queued_a(&mut second).await;
        send(&mut second, ack(ID)).await;
        no_application_data(&mut second).await;
        clear(&mut second).await;
        advance(Duration::from_millis(80)).await;
        no_application_data(&mut second).await;
        send(&mut second, ack(ID)).await;
        audio_and_marker(&mut second, 20, 0x7e, "b1").await;
        finish(&mut second).await;
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn private_wire_values_are_absent_from_summary() {
    bounded(async {
        let service = Service::start(true).await;
        let mut peer = service.peer().await;
        send(&mut peer, start(8000)).await;
        send(
            &mut peer,
            json!({"event":"dtmf","dtmf":{"digit":"fake-private-digit"}}),
        )
        .await;
        send(&mut peer, media(PAYLOAD)).await;
        audio_and_marker(&mut peer, 40, 0xfe, "a1").await;
        close(&mut peer).await;
        let value = service.summary().await.to_string();
        for private in [
            ID,
            "fake-private-call",
            "fake-private-account",
            "fake-private-header",
            "fake-private-digit",
            PAYLOAD,
            "987654321",
        ] {
            assert!(!value.contains(private));
        }
    })
    .await;
}
