use std::{fs, future::Future, path::PathBuf, process::Command, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{WebSocketStream, accept_async, tungstenite::Message};

type Socket = WebSocketStream<TcpStream>;
const PRIVATE_MARKER: &str = "private-marker-canary-5c27";

async fn message(socket: &mut Socket) -> Value {
    let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
    serde_json::from_str(&text).unwrap()
}

async fn send(socket: &mut Socket, value: Value) {
    socket.send(Message::text(value.to_string())).await.unwrap();
}

async fn audio(socket: &mut Socket, stream: &str, tag: u8, frames: usize) {
    let payload = STANDARD.encode([tag; 160]);
    for _ in 0..frames {
        send(
            socket,
            json!({"event":"playAudio","streamId":stream,
            "media":{"contentType":"audio/x-mulaw","sampleRate":8000,"payload":payload}}),
        )
        .await;
    }
}

async fn until(socket: &mut Socket, event: &str) -> Value {
    loop {
        let value = message(socket).await;
        if value["event"] == event {
            return value;
        }
        assert_eq!(value["event"], "media");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    EarlyB,
    AckFirst,
    NoB,
    EarlyDisconnect,
}

async fn application(listener: TcpListener, case: Case) -> String {
    let (stream, _) = listener.accept().await.unwrap();
    let mut socket = accept_async(stream).await.unwrap();
    let start = message(&mut socket).await;
    assert_eq!(start["event"], "start");
    assert_eq!(start["start"]["tracks"], json!(["inbound"]));
    assert_eq!(
        start["start"]["mediaFormat"],
        json!({"encoding":"audio/x-mulaw","sampleRate":8000})
    );
    let stream = start["start"]["streamId"].as_str().unwrap();
    audio(&mut socket, stream, 0xde, 100).await;
    send(
        &mut socket,
        json!({"event":"checkpoint","streamId":stream,"name":"cancel-at-clear"}),
    )
    .await;
    let trigger = message(&mut socket).await;
    assert_eq!(trigger["event"], "media");
    assert_eq!(trigger["streamId"], stream);
    assert_eq!(
        STANDARD
            .decode(trigger["media"]["payload"].as_str().unwrap())
            .unwrap(),
        [0xff; 160]
    );
    send(&mut socket, json!({"event":"clearAudio","streamId":stream})).await;
    if case == Case::EarlyB {
        // Queue B before reading anything else from the socket. A peer whose
        // reader sleeps during the hold would observe B on the wrong side.
        audio(&mut socket, stream, 0x5e, 2).await;
    }
    let ack = until(&mut socket, "clearedAudio").await;
    assert_eq!(ack["streamId"], stream);
    if matches!(case, Case::AckFirst | Case::EarlyDisconnect) {
        audio(&mut socket, stream, 0x5e, 2).await;
    }
    if matches!(case, Case::EarlyB | Case::AckFirst) {
        send(
            &mut socket,
            json!({"event":"checkpoint","streamId":stream,"name":PRIVATE_MARKER}),
        )
        .await;
        let played = until(&mut socket, "playedStream").await;
        assert_eq!(played["name"], PRIVATE_MARKER);
        assert_eq!(
            played,
            json!({"event":"playedStream","name":PRIVATE_MARKER})
        );
    }
    if case == Case::EarlyDisconnect {
        socket.close(None).await.unwrap();
    }
    while let Some(message) = socket.next().await {
        match message.unwrap() {
            Message::Close(_) => {
                let _ = socket.flush().await;
                break;
            }
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["event"], "media");
            }
            _ => panic!("unexpected peer control message"),
        }
    }
    stream.to_owned()
}

struct Output {
    exit: i32,
    report: Value,
    rows: Vec<Value>,
    audio: Option<Value>,
}

async fn run(case: Case) -> Output {
    capture(
        &["--fixture", "python-example-v1", "--ack-delay-ms", "250"],
        |listener| application(listener, case),
    )
    .await
}

async fn capture<F: Future<Output = String>>(
    flags: &'static [&'static str],
    app: impl FnOnce(TcpListener) -> F,
) -> Output {
    timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("ws://{}/media", listener.local_addr().unwrap());
        let work = tempfile::tempdir().unwrap();
        let out = work.path().join("out");
        let child_path = out.clone();
        let child_target = target.clone();
        let child = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_vt"))
                .args(["test", &child_target, "--profile", "vobiz-barge-in"])
                .args(flags)
                .arg("--out")
                .arg(child_path)
                .output()
                .unwrap()
        });
        let stream = app(listener).await;
        let result = child.await.unwrap();
        let report = read(out.join("report.json"));
        let log = fs::read_to_string(out.join("peer.jsonl")).unwrap();
        let audio_path = out.join("audio.json");
        let audio = audio_path.is_file().then(|| read(audio_path));
        for artifact in [
            report.to_string(),
            log.clone(),
            String::from_utf8(result.stdout).unwrap(),
            String::from_utf8(result.stderr).unwrap(),
            audio.as_ref().map_or_else(String::new, Value::to_string),
        ] {
            assert!(!artifact.contains(&stream));
            assert!(!artifact.contains(PRIVATE_MARKER));
            for tag in [0xde, 0x5e, 0x3c] {
                assert!(!artifact.contains(&STANDARD.encode([tag; 160])));
            }
            assert!(!artifact.contains(&target));
        }
        Output {
            exit: result.status.code().unwrap(),
            report,
            audio,
            rows: log
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        }
    })
    .await
    .expect("bounded external peer test")
}

fn read(path: PathBuf) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn tagged_b_received_while_ack_is_held_is_a_witnessed_failure() {
    let output = run(Case::EarlyB).await;
    assert_eq!(output.exit, 1, "B received during the hold must fail");
    assert_eq!(output.report["code"], "observed_before_ack");
    let witness = &output.report["witness"];
    let first = &witness["first_b_rx"];
    let ack = &witness["ack_begin"];
    assert!(first["seq"].as_u64().unwrap() < ack["seq"].as_u64().unwrap());
    assert_eq!(
        output.report["early_by_us"].as_u64(),
        Some(ack["us"].as_u64().unwrap() - first["us"].as_u64().unwrap())
    );
}

#[tokio::test]
async fn ack_before_b_can_pass_and_playout_is_not_immediate() {
    let output = run(Case::AckFirst).await;
    assert_eq!(output.exit, 0);
    assert_eq!(output.report["code"], "observed_after_ack");
    let witness = &output.report["witness"];
    assert!(
        witness["ack_done"]["seq"].as_u64().unwrap()
            < witness["first_b_rx"]["seq"].as_u64().unwrap()
    );
    let played = output
        .rows
        .iter()
        .find(|row| row["event"] == "marker_sent")
        .unwrap();
    assert_eq!(played["marker"], 2);
    let first_b = witness["first_b_rx"]["us"].as_u64().unwrap();
    assert!(played["us"].as_u64().unwrap() >= first_b + 40_000);
    assert!(
        output
            .rows
            .iter()
            .any(|row| row["event"] == "marker_cancelled" && row["marker"] == 1)
    );
}

#[tokio::test]
async fn no_b_or_early_disconnect_cannot_pass() {
    for (case, code) in [
        (Case::NoB, "no_b_observed"),
        (Case::EarlyDisconnect, "truncated_evidence"),
    ] {
        let output = run(case).await;
        assert_eq!(output.exit, 2);
        assert_eq!(output.report["code"], code);
    }
}

#[test]
fn refuses_overwrites_and_unsafe_destinations() {
    let work = tempfile::tempdir().unwrap();
    let old = work.path().join("existing");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("report.json"), b"keep").unwrap();
    let invoke = |url, out: &std::path::Path| {
        Command::new(env!("CARGO_BIN_EXE_vt"))
            .args(["test", url, "--profile", "vobiz-barge-in", "--out"])
            .arg(out)
            .output()
            .unwrap()
    };
    assert!(!invoke("ws://127.0.0.1:1/media", &old).status.success());
    assert_eq!(fs::read(old.join("report.json")).unwrap(), b"keep");
    for url in [
        "ws://localhost:80/media",
        "ws://127.0.0.1/media",
        "ws://127.0.0.1:123/media?private-canary",
        "ws://user:secret@127.0.0.1:1/media",
        "ws://127.0.0.1:1/media#secret",
        "ws://192.0.2.1:1/media",
        "wss://127.0.0.1:1/media",
    ] {
        let out = work.path().join("invalid");
        let result = invoke(url, &out);
        assert!(!result.status.success());
        assert!(!out.exists());
        assert!(!String::from_utf8_lossy(&result.stderr).contains(url));
    }
}
const MARKER_A: &str = "private-cancelled-marker-a";
const MARKER_B: &str = "private-cancelled-marker-b";
const MARKER_C: &str = "private-completed-marker-c";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TwoCase {
    Gated,
    EarlyC,
    EarlyB,
    OmitSecondWithoutC,
    OmitSecondWithC,
    Overlap,
    FirstOnly,
    RetiredB,
}

impl TwoCase {
    fn has_second_clear(self) -> bool {
        !matches!(self, Self::Overlap | Self::FirstOnly)
    }

    fn omits_ack(self) -> bool {
        matches!(self, Self::OmitSecondWithoutC | Self::OmitSecondWithC)
    }
}

async fn two_turn_application(listener: TcpListener, case: TwoCase) -> String {
    let (stream, _) = listener.accept().await.unwrap();
    stream.set_nodelay(true).unwrap();
    let mut socket = accept_async(stream).await.unwrap();
    let start = message(&mut socket).await;
    let stream = start["start"]["streamId"].as_str().unwrap();
    let clear = json!({"event":"clearAudio","streamId":stream});
    let ack = json!({"event":"clearedAudio","streamId":stream});
    let marker = |name| json!({"event":"checkpoint","streamId":stream,"name":name});

    audio(&mut socket, stream, 0xde, 100).await;
    send(&mut socket, marker(MARKER_A)).await;
    assert_eq!(message(&mut socket).await["event"], "media");
    send(&mut socket, clear.clone()).await;
    if case == TwoCase::Overlap {
        send(&mut socket, clear.clone()).await;
    }
    if case == TwoCase::EarlyB {
        audio(&mut socket, stream, 0x5e, 30).await;
        send(&mut socket, marker(MARKER_B)).await;
    }
    assert_eq!(until(&mut socket, "clearedAudio").await, ack);
    if case != TwoCase::EarlyB {
        audio(&mut socket, stream, 0x5e, 30).await;
        send(&mut socket, marker(MARKER_B)).await;
    }

    let mut played = Vec::new();
    if case.has_second_clear() {
        send(&mut socket, clear).await;
        if matches!(case, TwoCase::EarlyC | TwoCase::OmitSecondWithC) {
            audio(&mut socket, stream, 0x3c, 2).await;
            send(&mut socket, marker(MARKER_C)).await;
        }
        if !case.omits_ack() {
            loop {
                let value = message(&mut socket).await;
                match value["event"].as_str() {
                    Some("clearedAudio") => {
                        assert_eq!(value, ack);
                        break;
                    }
                    Some("media") => {}
                    Some("playedStream") => played.push(value),
                    other => panic!("unexpected peer event {other:?} in {case:?}"),
                }
            }
        }
        if matches!(case, TwoCase::Gated | TwoCase::EarlyB | TwoCase::RetiredB) {
            if case == TwoCase::RetiredB {
                audio(&mut socket, stream, 0x5e, 1).await;
            }
            audio(&mut socket, stream, 0x3c, 2).await;
            send(&mut socket, marker(MARKER_C)).await;
        }
    }

    let expected_marker = match case {
        TwoCase::Overlap | TwoCase::FirstOnly => Some(MARKER_B),
        TwoCase::OmitSecondWithoutC => None,
        _ => Some(MARKER_C),
    };
    loop {
        match socket.next().await.expect("peer close").unwrap() {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                match value["event"].as_str() {
                    Some("media") => {}
                    Some("playedStream") => played.push(value),
                    other => panic!("unexpected peer event {other:?} in {case:?}"),
                }
            }
            Message::Close(_) => {
                socket.flush().await.unwrap();
                break;
            }
            _ => panic!("unexpected WebSocket frame"),
        }
    }
    let expected: Vec<_> = expected_marker
        .into_iter()
        .map(|name| json!({"event":"playedStream","name":name}))
        .collect();
    assert_eq!(played, expected, "{case:?}");
    stream.to_owned()
}

fn us(point: &Value) -> u64 {
    point["us"].as_u64().unwrap()
}

fn seq(point: &Value) -> u64 {
    point["seq"].as_u64().unwrap()
}

fn assert_point(rows: &[Value], point: &Value, event: &str, turn: Option<&str>) {
    let row = &rows[(seq(point) - 1) as usize];
    assert_eq!(seq(row), seq(point));
    assert_eq!(us(row), us(point));
    assert_eq!(row["event"], event);
    if let Some(turn) = turn {
        assert_eq!(row["turn"], turn);
    }
}

#[tokio::test]
async fn two_clear_loopback_matrix() {
    let mut tests = tokio::task::JoinSet::new();
    for (case, exit, code) in [
        (TwoCase::Gated, 0, "all_cycles_pass"),
        (TwoCase::EarlyC, 1, "observed_before_ack"),
        (TwoCase::EarlyB, 1, "observed_before_ack"),
        (TwoCase::OmitSecondWithoutC, 2, "no_replacement_observed"),
        (TwoCase::OmitSecondWithC, 1, "observed_without_ack"),
        (TwoCase::Overlap, 2, "ambiguous_clear"),
        (TwoCase::FirstOnly, 2, "missing_cycle"),
        (TwoCase::RetiredB, 1, "retired_turn_audio"),
    ] {
        tests.spawn(async move {
            let flags: &[_] = if case.omits_ack() {
                &["--fixture", "two-clear-v1", "--ack-delays-ms", "250,none"]
            } else {
                &["--fixture", "two-clear-v1", "--ack-delays-ms", "250,250"]
            };
            let output = capture(flags, |socket| two_turn_application(socket, case)).await;
            assert!(output.audio.is_none());

            let report = &output.report;
            assert_eq!(output.exit, exit, "{case:?} {report}");
            assert_eq!(
                report["verdict"],
                ["PASS", "FAIL", "INCONCLUSIVE"][exit as usize]
            );
            assert_eq!(report["code"], code, "{case:?}");
            assert_eq!(report["source"], "external_loopback");
            assert_eq!(report["dropped"], 0);
            assert_eq!(report["protocol"]["verdict"], "PASS");
            assert_eq!(report["ordering"]["code"], code);
            let rows = &output.rows;
            for (index, row) in rows.iter().enumerate() {
                assert_eq!(seq(row), index as u64 + 1);
                if index > 0 {
                    assert!(us(row) >= us(&rows[index - 1]));
                }
            }
            for marker in [MARKER_A, MARKER_B, MARKER_C] {
                assert!(!report.to_string().contains(marker));
                assert!(!rows.iter().any(|row| row.to_string().contains(marker)));
            }
            let audio_count = |turn| {
                rows.iter()
                    .filter(|r| r["event"] == "audio_rx" && r["turn"] == turn)
                    .count()
            };
            assert_eq!(audio_count("a"), 100);
            assert_eq!(
                audio_count("b"),
                if case == TwoCase::RetiredB { 31 } else { 30 }
            );
            let c_expected = case.has_second_clear() && case != TwoCase::OmitSecondWithoutC;
            assert_eq!(audio_count("c"), if c_expected { 2 } else { 0 });
            let count = |event| rows.iter().filter(|r| r["event"] == event).count();
            assert_eq!(
                count("additional_clear_rx"),
                usize::from(case == TwoCase::Overlap)
            );
            let ack_count = 1 + usize::from(case.has_second_clear() && !case.omits_ack());
            assert_eq!(count("ack_begin"), ack_count);
            assert_eq!(count("ack_done"), ack_count);
            assert_eq!(rows.last().unwrap()["event"], "peer_closed");
            let cancelled: Vec<_> = rows
                .iter()
                .filter(|r| r["event"] == "marker_cancelled")
                .map(|r| r["marker"].as_u64().unwrap())
                .collect();
            assert_eq!(
                cancelled,
                if case.has_second_clear() {
                    vec![1, 2]
                } else {
                    vec![1]
                }
            );

            let cycles = report["cycles"].as_array().unwrap();
            assert_eq!(cycles.len(), 1 + usize::from(case.has_second_clear()));
            for (index, cycle) in cycles.iter().enumerate() {
                assert_eq!(cycle["cycle"], index + 1);
                let w = &cycle["witness"];
                let clear = &w["clear_rx"];
                let first = &w["first_rx"];
                let begin = &w["ack_begin"];
                let done = &w["ack_done"];
                assert_point(rows, clear, "clear_rx", None);
                if index == 1 {
                    assert!(seq(clear) > seq(&cycles[0]["witness"]["ack_done"]));
                }
                if index == 0 || c_expected {
                    let turn = ["b", "c"][index];
                    assert_point(rows, first, "audio_rx", Some(turn));
                    assert!(seq(clear) < seq(first));
                    assert_eq!(
                        seq(first),
                        seq(rows
                            .iter()
                            .find(|row| row["event"] == "audio_rx"
                                && row["turn"] == turn
                                && seq(row) > seq(clear))
                            .unwrap())
                    );
                } else {
                    assert!(first.is_null());
                }
                if index == 1 && case.omits_ack() {
                    assert!(begin.is_null() && done.is_null());
                    assert_eq!(cycle["code"], code);
                    assert!(cycle["early_by_us"].is_null());
                    continue;
                }
                assert_point(rows, begin, "ack_begin", None);
                assert_point(rows, done, "ack_done", None);
                assert!(seq(clear) < seq(begin) && seq(begin) < seq(done));
                assert!(us(begin) - us(clear) >= 250_000);
                if (index == 0 && case == TwoCase::EarlyB)
                    || (index == 1 && case == TwoCase::EarlyC)
                {
                    assert_eq!(cycle["code"], "observed_before_ack");
                    assert!(seq(first) < seq(begin));
                    assert_eq!(cycle["early_by_us"], us(begin) - us(first));
                } else {
                    let expected = if index == 1 && case == TwoCase::RetiredB {
                        "retired_turn_audio"
                    } else {
                        "observed_after_ack"
                    };
                    assert_eq!(cycle["code"], expected);
                    assert_eq!(cycle["replacement_ordering"], "observed_after_ack");
                    assert!(seq(done) < seq(first));
                    assert!(cycle["early_by_us"].is_null());
                }
            }
            let retired = &report["retired_b_rx"];
            if case == TwoCase::RetiredB {
                assert_point(rows, retired, "audio_rx", Some("b"));
                let w = &cycles[1]["witness"];
                assert!(seq(&w["ack_done"]) < seq(retired) && seq(retired) < seq(&w["first_rx"]));
            } else {
                assert!(retired.is_null());
            }
            println!(
                "{case:?} {} {code} cycles={} retired_b={retired}",
                report["verdict"], report["cycles"]
            );
        });
    }
    while let Some(result) = tests.join_next().await {
        result.unwrap();
    }
}

#[test]
fn two_clear_requires_exactly_two_exclusive_delays() {
    let work = tempfile::tempdir().unwrap();
    for flags in [
        vec!["--fixture", "two-clear-v1"],
        vec!["--fixture", "two-clear-v1", "--ack-delay-ms", "8"],
        vec!["--fixture", "two-clear-v1", "--ack-delays-ms", "80"],
        vec!["--fixture", "two-clear-v1", "--ack-delays-ms", "80,80,"],
        vec!["--fixture", "two-clear-v1", "--ack-delays-ms", ",80"],
        vec!["--fixture", "two-clear-v1", "--ack-delays-ms", "80, 80"],
        vec!["--fixture", "two-clear-v1", "--ack-delays-ms", "80,+80"],
        vec!["--fixture", "two-clear-v1", "--ack-delays-ms", "80,1001"],
        vec![
            "--fixture",
            "two-clear-v1",
            "--ack-delays-ms",
            "80,none",
            "--ack-delay-ms",
            "8",
        ],
        vec![
            "--fixture",
            "two-clear-v1",
            "--ack-delay-ms",
            "none",
            "--ack-delays-ms",
            "80,none",
        ],
        vec!["--fixture", "python-example-v1", "--ack-delays-ms", "80,80"],
        vec!["--ack-delays-ms", "80,80"],
    ] {
        let out = work.path().join("invalid");
        let result = Command::new(env!("CARGO_BIN_EXE_vt"))
            .args([
                "test",
                "ws://127.0.0.1:1/media",
                "--profile",
                "vobiz-barge-in",
            ])
            .args(&flags)
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap();
        assert!(!result.status.success() && !out.exists(), "{flags:?}");
    }
}
const INVALID_PAYLOAD: &str = "private-audio-payload!";
const UNSUPPORTED_FORMAT: &str = "private-unsupported-format";
const WAVE: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x02\0\0\0\xff\xff";

async fn diagnostic_application(listener: TcpListener, malformed: bool) -> String {
    let (stream, _) = listener.accept().await.unwrap();
    let mut socket = accept_async(stream).await.unwrap();
    let start = message(&mut socket).await;
    let stream = start["start"]["streamId"].as_str().unwrap();

    let frame = |content_type: &str, payload: String| {
        json!({
            "event":"playAudio","streamId":stream,
            "media":{"contentType":content_type,"sampleRate":8000,"payload":payload}
        })
    };
    let example_zero = [0xfb; 160]; // Pinned example, measured by check_codec.py.
    let audioop_zero = [vt_wire::encode_mulaw_audioop_312(0); 160];
    assert_ne!(example_zero, audioop_zero);
    let mut broken_wave = WAVE.to_vec();
    broken_wave[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    for bytes in [
        &[0xff; 159][..],
        &example_zero,
        &audioop_zero,
        &[0xff; 480],
        &[0xff; 481],
        WAVE,
        &WAVE[..12],
        &WAVE[12..],
        &broken_wave,
    ] {
        send(&mut socket, frame("audio/x-mulaw", STANDARD.encode(bytes))).await;
    }
    if malformed {
        for (format, payload) in [
            (UNSUPPORTED_FORMAT, STANDARD.encode(audioop_zero)),
            ("audio/x-mulaw", INVALID_PAYLOAD.into()),
            ("audio/x-mulaw", String::new()),
            ("audio/x-mulaw", STANDARD.encode(vec![0xff; 8193])),
        ] {
            send(&mut socket, frame(format, payload)).await;
        }
    }
    while let Some(message) = socket.next().await {
        match message.unwrap() {
            Message::Text(text) => {
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["event"], "media");
            }
            Message::Close(_) => {
                socket.flush().await.unwrap();
                break;
            }
            _ => panic!("unexpected peer frame"),
        }
    }
    stream.to_owned()
}

#[tokio::test]
async fn audio_diagnostics_classify_wire_frames_without_changing_verdicts() {
    let (with, without, advisory) = tokio::join!(
        capture(&["--audio-diagnostics"], |listener| diagnostic_application(
            listener, true
        )),
        capture(&[], |listener| diagnostic_application(listener, true)),
        capture(&["--audio-diagnostics"], |listener| diagnostic_application(
            listener, false
        ))
    );
    assert_eq!(with.exit, 1);
    assert_eq!(with.exit, without.exit);
    assert_eq!(with.report, without.report);
    assert_eq!(with.report["code"], "invalid_audio");
    assert!(without.audio.is_none());
    assert_eq!(advisory.exit, 2); // Generic mode has no typed turn evidence.
    assert_eq!(advisory.report["protocol"]["verdict"], "PASS");

    let audio = with.audio.unwrap();
    assert_eq!(
        audio,
        json!({
            "play_audio_frames":13,
            "unsupported_format":1,
            "invalid_base64":1,
            "empty_payload":1,
            "oversized_payload":1,
            "wave_container_candidates":1,
            "raw_duration":{
                "frames":8,
                "shorter_than_20_ms":4,
                "within_20_to_60_ms":3,
                "longer_than_60_ms":1,
                "min_us":1500,
                "max_us":60125
            }
        })
    );
    let advisory_audio = advisory.audio.unwrap();
    assert_eq!(advisory_audio["play_audio_frames"], 9);
    assert_eq!(advisory_audio["raw_duration"], audio["raw_duration"]);
    assert_eq!(advisory_audio["wave_container_candidates"], 1);
    let exported = json!([audio, with.report, with.rows]).to_string();
    for canary in [
        UNSUPPORTED_FORMAT.to_owned(),
        INVALID_PAYLOAD.to_owned(),
        STANDARD.encode(WAVE),
        STANDARD.encode([0xfb; 160]),
        STANDARD.encode([0xff; 160]),
    ] {
        assert!(!exported.contains(&canary));
    }
    println!("Day 9 controlled wire diagnostics: {audio}");
}
