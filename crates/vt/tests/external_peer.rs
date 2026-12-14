use std::{fs, path::PathBuf, process::Command, time::Duration};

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
}

async fn run(case: Case) -> Output {
    timeout(Duration::from_secs(10), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("ws://{}/media", listener.local_addr().unwrap());
        let work = tempfile::tempdir().unwrap();
        let out = work.path().join("out");
        let child_path = out.clone();
        let child_target = target.clone();
        let child = tokio::task::spawn_blocking(move || {
            Command::new(env!("CARGO_BIN_EXE_vt"))
                .args([
                    "test",
                    &child_target,
                    "--profile",
                    "vobiz-barge-in",
                    "--fixture",
                    "python-example-v1",
                    "--ack-delay-ms",
                    "250",
                    "--out",
                ])
                .arg(child_path)
                .output()
                .unwrap()
        });
        let stream = application(listener, case).await;
        let result = child.await.unwrap();
        let report = read(out.join("report.json"));
        let log = fs::read_to_string(out.join("peer.jsonl")).unwrap();
        for artifact in [
            report.to_string(),
            log.clone(),
            String::from_utf8(result.stdout).unwrap(),
            String::from_utf8(result.stderr).unwrap(),
        ] {
            assert!(!artifact.contains(&stream));
            assert!(!artifact.contains(PRIVATE_MARKER));
            assert!(!artifact.contains(&STANDARD.encode([0xde; 160])));
            assert!(!artifact.contains(&target));
        }
        Output {
            exit: result.status.code().unwrap(),
            report,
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
