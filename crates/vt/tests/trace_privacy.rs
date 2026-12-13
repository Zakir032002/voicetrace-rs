use std::{
    fs::{self, File},
    path::Path,
    process::{Child, Command, Output},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        Message,
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

const CALL: &str = "private-day3-call-canary";
const ACCOUNT: &str = "private-day3-account-canary";
const STREAM: &str = "private-day3-stream-canary";
const HEADERS: &str = "private-day3-header-canary";
const AUDIO: &str = "private-day3-audio-canary";
const DTMF: &str = "private-day3-dtmf-canary";
const INVALID: &str = "private-day3-invalid-%-canary";
const CLOSE: &str = "private-day3-close-canary";
const UNKNOWN: &str = "private-day3-unknown-field-canary";
const TOKEN: &str = "private-day3-url-token-canary";

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn audit(path: &Path, json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vt"));
    command.arg("audit").arg(path);
    if json {
        command.arg("--json");
    }
    command.output().unwrap()
}

fn check_redaction(bytes: &[u8]) {
    let canaries = [
        CALL, ACCOUNT, STREAM, HEADERS, AUDIO, DTMF, INVALID, CLOSE, UNKNOWN, TOKEN,
    ];
    let text = String::from_utf8_lossy(bytes);
    for canary in canaries {
        assert!(
            !text.contains(canary) && !text.contains(&STANDARD.encode(canary)),
            "private data leaked into an artifact or diagnostic",
        );
    }
}

fn peer_start() -> Value {
    json!({"event":"start","sequenceNumber":0,
        "start":{"callId":CALL,"streamId":STREAM,"accountId":ACCOUNT,"tracks":["inbound"],
            "mediaFormat":{"encoding":"audio/x-mulaw","sampleRate":8000}},
        "extra_headers":HEADERS})
}

fn peer_media(payload: &str) -> Value {
    json!({"event":"media","sequenceNumber":1,"streamId":STREAM,
        "media":{"track":"inbound","timestamp":"1","chunk":1,"payload":payload}})
}

enum Case {
    Complete,
    InvalidAudio,
    Disconnect,
}

async fn capture(case: Case, work: &Path) -> Vec<u8> {
    let app = work.join("app.json");
    let trace = work.join("session.jsonl");
    let log = work.join("app.stderr");
    let stdout = work.join("app.stdout");
    let mut service = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_vt"))
            .args([
                "serve",
                "--local",
                "--bind",
                "127.0.0.1:0",
                "--once",
                "--summary",
            ])
            .arg(&app)
            .arg("--trace")
            .arg(&trace)
            .stdout(File::create(&stdout).unwrap())
            .stderr(File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let address = loop {
        let output = fs::read_to_string(&log).unwrap();
        if let Some(addr) = output
            .lines()
            .find_map(|line| line.strip_prefix("listening on http://"))
        {
            break addr.to_string();
        }
        assert!(
            service.0.try_wait().unwrap().is_none(),
            "service failed before binding"
        );
        sleep(Duration::from_millis(5)).await;
    };
    let (mut peer, _) = connect_async(format!("ws://{address}/media?token={TOKEN}"))
        .await
        .unwrap();
    for input in [
        peer_start(),
        json!({"event":"dtmf","dtmf":{"digit":DTMF}}),
        peer_media(&STANDARD.encode(AUDIO)),
    ] {
        peer.send(Message::Text(input.to_string().into()))
            .await
            .unwrap();
    }
    if matches!(case, Case::InvalidAudio) {
        peer.send(Message::Text(peer_media(INVALID).to_string().into()))
            .await
            .unwrap();
    }
    let mut frames = 0;
    while let Some(frame) = peer.next().await {
        match frame.unwrap() {
            Message::Close(_) => break,
            Message::Text(text) => {
                let command: Value = serde_json::from_str(&text).unwrap();
                let event = command["event"].as_str().unwrap();
                if event == "playAudio" {
                    frames += 1;
                }
                if event == "stop" || (matches!(case, Case::Disconnect) && event == "checkpoint") {
                    peer.send(Message::Close(Some(CloseFrame {
                        code: CloseCode::Normal,
                        reason: CLOSE.into(),
                    })))
                    .await
                    .unwrap();
                } else {
                    let response = match event {
                        "checkpoint" => {
                            Some(json!({"event":"playedStream","name": command["name"]}))
                        }
                        "clearAudio" => Some(json!({"event":"clearedAudio","streamId":STREAM})),
                        _ => None,
                    };
                    if let Some(response) = response {
                        peer.send(Message::Text(response.to_string().into()))
                            .await
                            .unwrap();
                    }
                }
            }
            _ => {}
        }
    }
    let status = loop {
        if let Some(status) = service.0.try_wait().unwrap() {
            break status;
        }
        sleep(Duration::from_millis(5)).await;
    };
    let (expected_exit, outcome, audit_exit) = match case {
        Case::Complete => (0, "completed", 0),
        Case::InvalidAudio => (1, "invalid_input", 2),
        Case::Disconnect => (1, "disconnected", 2),
    };
    assert_eq!(status.code(), Some(expected_exit));
    if matches!(case, Case::Complete) {
        assert_eq!(frames, 60);
    }
    let bytes = fs::read(&trace).unwrap();
    for artifact in [&app, &trace, &stdout, &log] {
        check_redaction(&fs::read(artifact).unwrap());
    }
    let app: Value = serde_json::from_slice(&fs::read(&app).unwrap()).unwrap();
    assert_eq!(app["outcome"], outcome);
    for json in [false, true] {
        let output = audit(&trace, json);
        assert_eq!(output.status.code(), Some(audit_exit));
        check_redaction(&output.stdout);
        check_redaction(&output.stderr);
        if json {
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["session_outcome"], outcome);
            assert_eq!(report["source"], "loopback");
        }
    }
    bytes
}

#[tokio::test]
async fn completed_and_failed_captures_redact_all_wire_canaries() {
    timeout(Duration::from_secs(8), async {
        for case in [Case::Complete, Case::InvalidAudio, Case::Disconnect] {
            let work = tempfile::tempdir().unwrap();
            capture(case, work.path()).await;
        }
    })
    .await
    .expect("privacy process test exceeded its deadline");
}

#[tokio::test]
async fn private_extra_fields_are_rejected_without_echo_even_with_valid_digest() {
    timeout(Duration::from_secs(5), async {
        let work = tempfile::tempdir().unwrap();
        let bytes = capture(Case::Complete, work.path()).await;
        let input = String::from_utf8(bytes).unwrap();
        let (body, footer) = input.rsplit_once("\n{\"kind\":\"footer\"").unwrap();
        let amended = format!("{{\"private_field\":\"{UNKNOWN}\",{}\n", &body[1..]);
        let mut footer: Value =
            serde_json::from_str(&format!("{{\"kind\":\"footer\"{footer}")).unwrap();
        footer["sha256"] = json!(format!("{:x}", Sha256::digest(amended.as_bytes())));
        let malicious = work.path().join("external.jsonl");
        fs::write(&malicious, format!("{amended}{footer}\n")).unwrap();
        for json in [false, true] {
            let output = audit(&malicious, json);
            assert_eq!(output.status.code(), Some(2));
            check_redaction(&output.stdout);
            check_redaction(&output.stderr);
            if json {
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(report["code"], "malformed_line");
            }
        }
        let stage = work.path().join(".vt-trace-stage-leftover");
        fs::write(&stage, input).unwrap();
        let output = audit(&stage, true);
        assert_eq!(output.status.code(), Some(2));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["code"], "unpublished_trace");
    })
    .await
    .expect("external trace test exceeded its deadline");
}
