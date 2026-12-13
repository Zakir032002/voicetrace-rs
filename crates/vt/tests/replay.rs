use std::{fs, path::Path, process::Command};

use serde_json::Value;
use sha2::{Digest, Sha256};
use vt_audit::Verdict;

fn execute(scenario: &Path, out: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_vt"))
        .arg("replay")
        .arg(scenario)
        .arg("--out")
        .arg(out)
        .args(["--seed", "42"])
        .output()
        .unwrap()
}

#[test]
fn replay_exports_independently_auditable_and_repeatable_evidence_without_overwrite() {
    let temp = tempfile::tempdir().unwrap();
    let scenario = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/delayed.toml");
    let first = temp.path().join("new-parent/first");
    let output = execute(&scenario, &first);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("eager audit | FAIL early_write"));
    assert!(stdout.contains("gated audit | PASS normal_release"));
    assert!(stdout.contains("Added gate wait +60000 us"));

    let original = fs::read(first.join("comparison.json")).unwrap();
    let manifest: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(manifest["seed"], 42);
    assert_eq!(manifest["added_wait_us"], 60_000);
    assert_eq!(
        manifest["scenario_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&scenario).unwrap()))
    );
    for (producer, verdict, first_b) in [
        ("eager", Verdict::Fail, 20_000),
        ("gated", Verdict::Pass, 80_000),
    ] {
        let path = first.join(format!("{producer}.jsonl"));
        let bytes = fs::read(&path).unwrap();
        let report = vt_audit::check(bytes.as_slice());
        assert_eq!(report.verdict, verdict);
        assert_eq!(manifest[producer]["producer"], producer);
        assert_eq!(
            manifest[producer]["trace_sha256"],
            format!("{:x}", Sha256::digest(&bytes))
        );
        assert_eq!(
            manifest[producer]["audit"],
            serde_json::to_value(report).unwrap()
        );
        assert_eq!(manifest[producer]["timing"]["first_b_written_us"], first_b);
        let standalone = Command::new(env!("CARGO_BIN_EXE_vt"))
            .arg("audit")
            .arg(path)
            .output()
            .unwrap();
        assert_eq!(
            standalone.status.code(),
            Some(i32::from(verdict.exit_code()))
        );
    }

    let second = temp.path().join("second");
    assert!(execute(&scenario, &second).status.success());
    for name in ["eager.jsonl", "gated.jsonl", "comparison.json"] {
        assert_eq!(
            fs::read(first.join(name)).unwrap(),
            fs::read(second.join(name)).unwrap()
        );
    }
    assert!(!execute(&scenario, &first).status.success());
    assert_eq!(fs::read(first.join("comparison.json")).unwrap(), original);

    let invalid = temp.path().join("invalid.toml");
    fs::write(&invalid, "not a scenario").unwrap();
    let bad_out = temp.path().join("invalid-out");
    assert!(!execute(&invalid, &bad_out).status.success());
    assert!(!bad_out.exists());
}
