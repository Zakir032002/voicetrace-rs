use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::Value;

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vt"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn demo_exports_deterministic_evidence_that_replays_and_audits_independently() {
    let work = tempfile::tempdir().unwrap();
    let first_dir = work.path().join("first");
    let second_dir = work.path().join("second");
    let first = first_dir.to_str().unwrap();
    let second = second_dir.to_str().unwrap();
    for directory in [first, second] {
        let output = cli(&["demo", "--out", directory]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for path in [
        "original.toml",
        "reduced.toml",
        "finding.json",
        "report.html",
        "original/eager.jsonl",
        "original/gated.jsonl",
        "original/comparison.json",
        "reduced/eager.jsonl",
        "reduced/gated.jsonl",
        "reduced/comparison.json",
    ] {
        assert_eq!(
            fs::read(first_dir.join(path)).unwrap(),
            fs::read(second_dir.join(path)).unwrap()
        );
    }

    let json = fs::read(first_dir.join("finding.json")).unwrap();
    let finding: Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(finding["stats"]["original_input_count"], 3);
    assert_eq!(finding["stats"]["reduced_input_count"], 0);
    assert_eq!(finding["stats"]["minimality"], "one-minimal");
    assert_eq!(finding["reduced"]["comparison"]["added_wait_us"], 60_000);
    let html = fs::read_to_string(first_dir.join("report.html")).unwrap();
    for text in [
        "Synthetic replay",
        "3 → 0",
        "20000 µs",
        "80000 µs",
        "60000 µs",
        "event #",
        "FAIL</span> early_write",
        "PASS</span> normal_release",
        "--seed 42",
    ] {
        assert!(html.contains(text), "report missing {text}");
    }
    assert!(!html.contains(first));

    for (producer, expected, code) in [("eager", 1, "early_write"), ("gated", 0, "normal_release")]
    {
        let trace = first_dir.join("reduced").join(format!("{producer}.jsonl"));
        let output = cli(&["audit", trace.to_str().unwrap(), "--json"]);
        assert_eq!(output.status.code(), Some(expected));
        let audit: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(audit["code"], code);
        assert_eq!(audit, finding["reduced"]["comparison"][producer]["audit"]);
    }
    let rerun = work.path().join("rerun");
    let reduced = first_dir.join("reduced.toml");
    let output = cli(&[
        "replay",
        reduced.to_str().unwrap(),
        "--out",
        rerun.to_str().unwrap(),
        "--seed",
        "42",
    ]);
    assert!(output.status.success());
    for name in ["eager.jsonl", "gated.jsonl", "comparison.json"] {
        assert_eq!(
            fs::read(rerun.join(name)).unwrap(),
            fs::read(first_dir.join("reduced").join(name)).unwrap()
        );
    }

    assert!(!cli(&["demo", "--out", first]).status.success());
    assert_eq!(fs::read(first_dir.join("finding.json")).unwrap(), json);
}

#[test]
fn shrink_exports_only_the_reduced_scenario_and_refuses_overwrite() {
    let work = tempfile::tempdir().unwrap();
    let input = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/noisy.toml");
    let output = work.path().join("reduced.toml");
    let args = [
        "shrink",
        input.to_str().unwrap(),
        "--out",
        output.to_str().unwrap(),
        "--seed",
        "42",
        "--budget",
        "250",
    ];
    let first = cli(&args);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let bytes = fs::read(&output).unwrap();
    let reduced = vt_lab::replay(&bytes, 42).unwrap();
    assert_eq!(reduced.eager.audit.code, "early_write");
    assert_eq!(reduced.gated.audit.code, "normal_release");
    assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1);
    assert!(!cli(&args).status.success());
    assert_eq!(fs::read(output).unwrap(), bytes);
}
