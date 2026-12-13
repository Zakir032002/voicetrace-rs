use std::{
    fs::{self, File},
    process::{Child, Command, Stdio},
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message};

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[tokio::test]
async fn incomplete_process_is_nonzero_and_reports_only_allowlisted_data() {
    timeout(Duration::from_secs(5), async {
        let work = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
        fs::create_dir_all(work).unwrap();
        let report_path = work.join(format!("app-{}.json", std::process::id()));
        let log_path = work.join(format!("app-{}.stderr", std::process::id()));
        let mut service = Service(
            Command::new(env!("CARGO_BIN_EXE_vt"))
                .args([
                    "serve",
                    "--local",
                    "--bind",
                    "127.0.0.1:0",
                    "--once",
                    "--summary",
                ])
                .arg(&report_path)
                .stdout(Stdio::null())
                .stderr(File::create(&log_path).unwrap())
                .spawn()
                .unwrap(),
        );

        let address = loop {
            let log = fs::read_to_string(&log_path).unwrap();
            if let Some(address) = log
                .lines()
                .find_map(|line| line.strip_prefix("listening on http://"))
            {
                break address.to_string();
            }
            assert!(
                service.0.try_wait().unwrap().is_none(),
                "server exited before listening"
            );
            sleep(Duration::from_millis(5)).await;
        };
        let (mut peer, _) =
            connect_async(format!("ws://{address}/media?token=fake-debug-url-token"))
                .await
                .unwrap();
        for input in [
            json!({"event": "start", "sequenceNumber": 0, "start": {
                "callId": "fake-debug-call", "streamId": "fake-debug-stream",
                "accountId": "fake-debug-account", "tracks": ["inbound"],
                "mediaFormat": {"encoding": "audio/x-mulaw", "sampleRate": 8000}},
                "extra_headers": "fake-debug-extra"}),
            json!({"event": "dtmf", "dtmf": {"digit": "fake-debug-dtmf"}}),
            json!({"event": "media", "sequenceNumber": 1, "streamId": "fake-debug-stream",
                "media": {"track": "inbound", "timestamp": "777777777", "chunk": 1,
                    "payload": "fake-debug-invalid-payload"}}),
        ] {
            peer.send(Message::Text(input.to_string().into()))
                .await
                .unwrap();
        }
        assert!(peer.next().await.unwrap().unwrap().is_close());
        let status = loop {
            if let Some(status) = service.0.try_wait().unwrap() {
                break status;
            }
            sleep(Duration::from_millis(5)).await;
        };
        assert_eq!(status.code(), Some(1));
        let report = fs::read_to_string(&report_path).unwrap();
        let diagnostics = fs::read_to_string(&log_path).unwrap();
        let summary: serde_json::Value = serde_json::from_str(&report).unwrap();
        assert_eq!(summary["outcome"], "invalid_input");
        assert_eq!(summary["protocol_error"], "invalid_audio");
        assert_eq!(summary["media_rx"], 0);
        assert!(!report.contains("fake-debug-"));
        assert!(!diagnostics.contains("fake-debug-"));
        assert!(!report.contains("777777777"));
        assert!(diagnostics.contains("session outcome: InvalidInput"));
    })
    .await
    .expect("vt process test exceeded five seconds");
}

#[test]
fn binary_rejects_unspecified_and_ipv6_addresses() {
    for address in ["0.0.0.0:0", "[::1]:0"] {
        let output = Command::new(env!("CARGO_BIN_EXE_vt"))
            .args(["serve", "--local", "--bind", address, "--once"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let diagnostics = String::from_utf8(output.stderr).unwrap();
        assert!(diagnostics.contains("bind must be an IPv4 loopback address"));
    }
}
