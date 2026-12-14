use std::{collections::BTreeSet, fmt::Write as _, fs, num::NonZeroU64, path::PathBuf};

use serde::Serialize;
use vt_audit::Verdict::{self, Fail, Inconclusive, Pass};
use vt_lab::{
    Run, Timing, replay,
    shrink::{Error as ShrinkError, Termination, reduce},
};
use vt_trace::{Event, InvalidTrace, MAX_EVENTS, Outcome, Recorder, Source};

const SEED: u64 = 42;
const DEADLINE: u64 = 120_000;
const VARIANTS: usize = 18;
const PER_VARIANT: usize = 64;

/// Inputs and test-only expectations. The oracle never calls the engine or
/// reads a decision or verdict to calculate what should happen.
#[derive(Default)]
struct Case {
    interrupt: u64,
    ready: u64,
    receipt: u64,
    ack_delay: Option<u64>,
    duplicate_delay: Option<u64>,
    foreign_delay: Option<u64>,
    stale: Option<u64>,
    close: Option<u64>,
    fail: bool,
    ack_first: bool,
}

impl Case {
    fn toml(&self) -> String {
        let mut text = format!(
            "version = 1\nclock = \"virtual_us\"\nclear_deadline_us = {DEADLINE}\n\
             pending_a_marker = \"cancel_on_clear\"\nstop_at_us = 1600000\n\
             interrupt_at_us = {}\nready_after_interrupt_us = {}\nclear_write_delay_us = {}\n\
             fail_clear_write = {}\nready_order = \"{}\"\n",
            self.interrupt,
            self.ready,
            self.receipt,
            self.fail,
            if self.ack_first {
                "ack_first"
            } else {
                "ready_first"
            },
        );
        for (key, value) in [
            ("clear_ack_after_write_us", self.ack_delay),
            ("duplicate_ack_after_write_us", self.duplicate_delay),
            ("wrong_stream_ack_after_write_us", self.foreign_delay),
            ("stale_a1_after_interrupt_us", self.stale),
            ("close_after_interrupt_us", self.close),
        ] {
            if let Some(value) = value {
                writeln!(text, "{key} = {value}").unwrap();
            }
        }
        text
    }

    // The generated cases all allow enough time for playback unless explicitly
    // disconnected or timed out. External close wins equal-tick normal work.
    fn expected(&self, eager: bool) -> Expected {
        let before_close = |tick| self.close.is_none_or(|close| tick < close);
        let failure = self.fail && before_close(self.receipt);
        let receipt = (!failure && before_close(self.receipt)).then_some(self.receipt);
        let ready = (before_close(self.ready) && (!failure || self.ready < self.receipt))
            .then_some(self.ready);
        let ack = receipt
            .zip(self.ack_delay)
            .map(|(receipt, delay)| receipt + delay)
            .filter(|&tick| before_close(tick));
        let qualifying = ack.filter(|&tick| tick < self.receipt + DEADLINE);
        let timeout = receipt
            .map(|tick| tick + DEADLINE)
            .filter(|&tick| qualifying.is_none() && self.close.is_none_or(|close| tick <= close));
        let write = ready.zip(receipt).and_then(|(ready, receipt)| {
            let first = if eager {
                ready.max(receipt)
            } else {
                ready.max(qualifying?)
            };
            (before_close(first) && timeout.is_none_or(|deadline| first < deadline))
                .then_some(first)
        });

        let outcome = if failure {
            Outcome::ClearWriteFailed
        } else if timeout.is_some() {
            Outcome::ClearTimeout
        } else if write.is_some_and(|tick| before_close(tick + 400_000)) {
            Outcome::Completed
        } else if self.close.is_some() {
            Outcome::Disconnected
        } else {
            Outcome::SessionTimeout
        };
        let ordering_failure = write.filter(|_| eager).and_then(|tick| match qualifying {
            None => Some(("early_write", ack.map(|ack| ack - tick))),
            Some(ack) if tick < ack => Some(("early_write", Some(ack - tick))),
            // Readiness held during a clear write authorizes the same-tick B
            // before the peer can confirm that receipt. For a scheduled tie
            // after an earlier receipt, the ack can precede the actual B write
            // even if readiness caused an early authorization.
            Some(ack) if tick == ack && self.ready < self.receipt => Some(("early_write", Some(0))),
            Some(ack) if tick == ack && !self.ack_first => Some(("early_start", Some(0))),
            Some(_) => None,
        });
        let (verdict, code, exposure) = if let Some((code, exposure)) = ordering_failure {
            (Fail, code, exposure)
        } else {
            match outcome {
                Outcome::Completed => (Pass, "normal_release", None),
                Outcome::ClearTimeout => (Pass, "safe_hold", None),
                Outcome::ClearWriteFailed => (Inconclusive, "uncertain_write", None),
                _ => (Inconclusive, "incomplete_session", None),
            }
        };
        let duplicates = usize::from(
            receipt
                .zip(self.duplicate_delay)
                .is_some_and(|(receipt, delay)| before_close(receipt + delay)),
        );
        let foreign = usize::from(
            receipt
                .zip(self.foreign_delay)
                .is_some_and(|(receipt, delay)| before_close(receipt + delay)),
        );
        let stale = usize::from(
            self.stale
                .is_some_and(|tick| before_close(tick) && (!failure || tick < self.receipt)),
        );
        Expected {
            timing: Timing {
                ready_us: ready,
                clear_receipt_us: receipt,
                matching_ack_received_us: ack,
                qualifying_ack_us: qualifying,
                first_b_written_us: write,
                timeout_us: timeout,
            },
            outcome,
            verdict,
            code,
            exposure,
            matching_acks: usize::from(ack.is_some()) + duplicates,
            foreign,
            stale,
        }
    }
}

#[derive(Debug, Serialize)]
struct Expected {
    timing: Timing,
    outcome: Outcome,
    verdict: Verdict,
    code: &'static str,
    exposure: Option<u64>,
    matching_acks: usize,
    foreign: usize,
    stale: usize,
}

fn generated(seed: u64) -> Vec<Case> {
    let mut state = seed;
    let mut jitter = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 32) % 7_000
    };
    (0..VARIANTS * PER_VARIANT)
        .map(|index| {
            let j = jitter();
            let receipt = 10_000 + jitter();
            let mut case = Case {
                interrupt: 180_000 + index as u64,
                receipt,
                ready: receipt + 20_000 + j,
                ack_delay: Some(60_000 + j),
                ..Case::default()
            };
            match index % VARIANTS {
                0 => {} // ready first
                1 => case.ack_delay = Some(j),
                2 | 3 => {
                    case.ready = receipt + 40_000 + j;
                    case.ack_delay = Some(40_000 + j);
                    case.ack_first = index % VARIANTS == 3;
                }
                4..=6 => case.ack_delay = Some(DEADLINE - 1 + (index % VARIANTS - 4) as u64),
                7 => case.ack_delay = None,
                8 => {
                    case.duplicate_delay = Some(80_000 + j);
                    case.foreign_delay = Some(j);
                    case.stale = Some(j + 1);
                }
                9 => {
                    case.ack_delay = None;
                    case.foreign_delay = Some(j);
                    case.stale = Some(j);
                }
                10 => {
                    case.ready = j;
                    case.fail = true;
                }
                11 => {
                    case.ready = j / 2;
                    case.close = Some(8_000 + j / 4);
                }
                12 => case.close = Some(receipt + 40_000 + j),
                13 => {
                    case.ready = receipt + DEADLINE + j + 1;
                    case.ack_delay = Some(j);
                }
                14 => {
                    case.ready = receipt + DEADLINE + j + 1;
                    case.ack_delay = None;
                }
                15 => {
                    case.ready = j;
                    case.ack_delay = Some(0);
                }
                16 => {
                    case.ready = j;
                    case.ack_delay = Some(1 + j);
                }
                17 => {
                    case.ack_delay = Some(j);
                    case.close = Some(receipt + 90_000 + j);
                }
                _ => unreachable!(),
            }
            case
        })
        .collect()
}

#[derive(Default, Serialize)]
struct Counts {
    scenarios: usize,
    validated: usize,
    policy_runs: usize,
    expected_passes: usize,
    expected_failures: usize,
    expected_inconclusive: usize,
    actual_inconclusive: usize,
    unexpected_inconclusive: usize,
    unexpected_panics: usize,
    false_passes: usize,
    false_failures: usize,
    unexpected_mismatches: usize,
}

fn artifact_dir(name: &str) -> PathBuf {
    let root = std::env::var_os("VT_VALIDATION_OUT").map_or_else(
        || PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("day6"),
        PathBuf::from,
    );
    let dir = root.join(format!("{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_json(path: PathBuf, value: &impl Serialize) {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap();
    bytes.push(b'\n');
    fs::write(path, bytes).unwrap();
}

fn mismatches(run: &Run, expected: &Expected, interrupt: u64) -> Vec<&'static str> {
    let mut errors = Vec::new();
    if run.timing != expected.timing {
        errors.push("timings");
    }
    if run.audit.session_outcome != Some(expected.outcome) {
        errors.push("session outcome");
    }
    if (run.audit.verdict, run.audit.code, run.audit.early_by_us)
        != (expected.verdict, expected.code, expected.exposure)
    {
        errors.push("audit verdict or witness");
    }
    let Ok(trace) = vt_trace::read(run.trace.as_slice()) else {
        errors.push("unreadable trace");
        return errors;
    };
    let ticks = |event| {
        trace
            .rows()
            .iter()
            .filter(|row| row.event == event)
            .map(|row| row.us.checked_sub(interrupt))
            .collect::<Vec<_>>()
    };
    let expected_ticks = |time: Option<u64>| time.map(Some).into_iter().collect::<Vec<_>>();
    if ticks(Event::FirstBWritten) != expected_ticks(expected.timing.first_b_written_us) {
        errors.push("first write trace");
    }
    if ticks(Event::ClearTimeout) != expected_ticks(expected.timing.timeout_us) {
        errors.push("timeout trace");
    }
    if ticks(Event::ClearAckRx).len() != expected.matching_acks
        || ticks(Event::OtherStreamAckRx).len() != expected.foreign
        || ticks(Event::StaleA1).len() != expected.stale
    {
        errors.push("peer stimuli trace");
    }
    errors
}

#[test]
fn independent_correctness_sweep() {
    let dir = artifact_dir("correctness");
    let cases = generated(SEED);
    let mut unique = BTreeSet::new();
    let mut counts = Counts {
        scenarios: cases.len(),
        ..Counts::default()
    };
    let mut failures = Vec::new();
    for (index, case) in cases.into_iter().enumerate() {
        let input = case.toml();
        unique.insert(input.clone());
        let result = match std::panic::catch_unwind(|| replay(input.as_bytes(), SEED)) {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(_) => {
                counts.unexpected_panics += 1;
                Err("replay panicked".into())
            }
        };
        if result.is_ok() {
            counts.validated += 1;
        }
        for (producer, eager) in [("eager", true), ("gated", false)] {
            let expected = case.expected(eager);
            match expected.verdict {
                Pass => counts.expected_passes += 1,
                Fail => counts.expected_failures += 1,
                Inconclusive => counts.expected_inconclusive += 1,
            }
            let (actual, timing, problems) = match &result {
                Ok(pair) => {
                    counts.policy_runs += 1;
                    let run = if eager { &pair.eager } else { &pair.gated };
                    match run.audit.verdict {
                        Pass if expected.verdict != Pass => counts.false_passes += 1,
                        Fail if expected.verdict != Fail => counts.false_failures += 1,
                        Inconclusive => {
                            counts.actual_inconclusive += 1;
                            counts.unexpected_inconclusive +=
                                usize::from(expected.verdict != Inconclusive);
                        }
                        _ => {}
                    }
                    (
                        Some(&run.audit),
                        Some(&run.timing),
                        mismatches(run, &expected, case.interrupt),
                    )
                }
                Err(_) => (None, None, vec!["replay error"]),
            };
            if !problems.is_empty() {
                counts.unexpected_mismatches += 1;
                let file = format!("case-{index:04}-{producer}.toml");
                fs::write(dir.join(&file), &input).unwrap();
                failures.push(serde_json::json!({
                    "file": file, "seed": SEED, "producer": producer,
                    "reproduce_from_artifact_directory": format!(
                        "cargo run --locked -p vt -- replay {file} --out rerun-{index}-{producer} --seed {SEED}"
                    ),
                    "expected": expected, "actual": actual, "actual_timing": timing,
                    "problems": problems, "replay_error": result.as_ref().err(),
                }));
            }
        }
    }
    let summary =
        serde_json::json!({"seed": SEED, "distinct_scenarios": unique.len(), "counts": counts});
    write_json(dir.join("summary.json"), &summary);
    write_json(dir.join("mismatches.json"), &failures);
    println!("{summary}");
    assert!(unique.len() >= 1_000 && unique.len() == counts.scenarios);
    assert!(
        failures.is_empty(),
        "{} unexpected policy results. Evidence in {}",
        failures.len(),
        dir.display()
    );
}

#[test]
fn decoder_and_auditor_hold_the_real_recorder_limit_including_session_end() {
    for over in [0, 1, 200] {
        let mut recorder = Recorder::new(Source::Synthetic, NonZeroU64::MIN, MAX_EVENTS);
        for (us, event) in [
            (0, Event::SessionStarted),
            (0, Event::A1Written),
            (1, Event::Interrupt),
            (1, Event::ClearRequested),
            (1, Event::ClearWritten),
        ] {
            recorder.observe(us, event);
        }
        for _ in 0..(MAX_EVENTS - 7 + over) {
            recorder.observe(2, Event::OtherStreamAckRx);
        }
        recorder.timeout(DEADLINE + 1, DEADLINE + 1);
        let trace = recorder.finish(DEADLINE + 1, Outcome::ClearTimeout);
        assert_eq!(trace.rows().len(), MAX_EVENTS);
        assert_eq!(trace.dropped(), over as u64);
        let mut bytes = Vec::new();
        trace.write(&mut bytes).unwrap();
        let audit = vt_audit::check(bytes.as_slice());
        if over == 0 {
            assert_eq!(trace.rows().last().unwrap().event, Event::SessionEnd);
            assert_eq!((audit.verdict, audit.code), (Pass, "safe_hold"));
            let footer = bytes[..bytes.len() - 1]
                .iter()
                .rposition(|&byte| byte == b'\n')
                .unwrap()
                + 1;
            assert_eq!(vt_audit::check(&bytes[..footer]).verdict, Inconclusive);
        } else {
            assert_eq!(
                vt_trace::read(bytes.as_slice()).err(),
                Some(InvalidTrace::DroppedRecords)
            );
            assert_eq!(
                (audit.verdict, audit.code),
                (Inconclusive, "dropped_records")
            );
        }
    }
}

#[test]
fn reducer_validates_all_subsets_across_three_failure_timings() {
    let dir = artifact_dir("reducer");
    let mut totals = (0, 0, 0);
    for (index, (ready, receipt, ack_delay)) in [
        (20_000, 0, 80_000),
        (10_000, 30_000, 0),
        (25_000, 45_000, 30_000),
    ]
    .into_iter()
    .enumerate()
    {
        for mask in 0_u32..8 {
            let case = Case {
                interrupt: 200_000,
                ready,
                receipt,
                ack_delay: Some(ack_delay),
                stale: (mask & 1 != 0).then_some(5_000),
                foreign_delay: (mask & 2 != 0).then_some(1_000),
                duplicate_delay: (mask & 4 != 0).then_some(ack_delay + 10_000),
                ..Case::default()
            };
            let original = case.toml();
            let reduction = reduce(original.as_bytes(), SEED, 250).unwrap();
            let reduced = reduction.reduced_bytes().to_vec();
            let again = reduce(original.as_bytes(), SEED, 250).unwrap();
            assert_eq!(reduced, again.reduced_bytes());
            let finding = reduction
                .verify_exports(original.as_bytes(), &reduced)
                .unwrap();
            let again = again.verify_exports(original.as_bytes(), &reduced).unwrap();
            assert_eq!(
                serde_json::to_vec(&finding).unwrap(),
                serde_json::to_vec(&again).unwrap()
            );
            assert_eq!(finding.stats.termination, Termination::OneMinimal);
            assert_eq!(
                finding.stats.original_input_count,
                mask.count_ones() as usize
            );
            assert_eq!(finding.stats.reduced_input_count, 0);

            let original_table: toml::Table = toml::from_str(&original).unwrap();
            let reduced_table: toml::Table =
                toml::from_str(std::str::from_utf8(&reduced).unwrap()).unwrap();
            assert_eq!(finding.stats.attempts, usize::from(mask != 0));
            for (key, value) in original_table {
                if !finding.stats.removed.contains(&key.as_str()) {
                    assert_eq!(reduced_table.get(&key), Some(&value), "{key}");
                }
            }

            for (label, experiment) in [
                ("original", &finding.original),
                ("reduced", &finding.reduced),
            ] {
                assert_eq!(
                    experiment.comparison.added_wait_us,
                    Some(receipt + ack_delay - ready.max(receipt))
                );
                for (eager, run) in [
                    (true, &experiment.comparison.eager),
                    (false, &experiment.comparison.gated),
                ] {
                    let mut expected = case.expected(eager);
                    if label == "reduced" {
                        expected.matching_acks = 1;
                        expected.foreign = 0;
                        expected.stale = 0;
                    }
                    assert!(mismatches(run, &expected, case.interrupt).is_empty());
                    let trace_path = dir.join(format!(
                        "timing-{index}-subset-{mask}-{label}-{}.jsonl",
                        run.producer
                    ));
                    fs::write(&trace_path, &run.trace).unwrap();
                    assert_eq!(
                        vt_audit::check(fs::File::open(trace_path).unwrap()),
                        run.audit
                    );
                }
            }
            totals.0 += 1;
            totals.1 += finding.stats.attempts;
            totals.2 += finding.stats.cache_hits;
        }
    }

    let noisy = include_bytes!("../../../fixtures/noisy.toml");
    let zero = reduce(noisy, SEED, 0).unwrap();
    assert_eq!(zero.reduced_bytes(), noisy);
    let zero = zero.verify_exports(noisy, noisy).unwrap();
    assert_eq!(zero.stats.termination, Termination::BudgetExhausted);
    assert_eq!(zero.stats.attempts, 0);
    assert_eq!(zero.stats.minimality, "unknown");
    for fixture in [
        include_bytes!("../../../fixtures/fast.toml").as_slice(),
        include_bytes!("../../../fixtures/missing.toml").as_slice(),
    ] {
        assert!(matches!(
            reduce(fixture, SEED, 250),
            Err(ShrinkError::UnsupportedBaseline)
        ));
    }
    let summary = serde_json::json!({
        "subset_cases": totals.0, "candidate_evaluations": totals.1, "cache_hits": totals.2,
        "zero_budget_candidate_evaluations": zero.stats.attempts, "unsupported_baselines": 2,
    });
    write_json(dir.join("summary.json"), &summary);
    println!("{summary}");
}
