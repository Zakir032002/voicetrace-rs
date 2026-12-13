use std::fmt::Write;

use vt_audit::Verdict::{Fail, Inconclusive, Pass};
use vt_lab::{Error, Run, Scenario, replay};
use vt_trace::{Event, Outcome, read};

const DELAYED: &[u8] = include_bytes!("../../../fixtures/delayed.toml");
const FAST: &[u8] = include_bytes!("../../../fixtures/fast.toml");
const MISSING: &[u8] = include_bytes!("../../../fixtures/missing.toml");

fn fixture(ready: u64, ack: Option<u64>, faults: &str) -> String {
    let mut text = format!(
        "version = 1\nclock = \"virtual_us\"\nclear_deadline_us = 120000\ninterrupt_at_us = 200000\n\
         ready_after_interrupt_us = {ready}\npending_a_marker = \"cancel_on_clear\"\nstop_at_us = 1500000\n"
    );
    if let Some(ack) = ack {
        writeln!(text, "clear_ack_after_write_us = {ack}").unwrap();
    }
    text.push_str(faults);
    text
}

fn events(run: &Run) -> Vec<(u64, Event)> {
    read(run.trace.as_slice())
        .unwrap()
        .rows()
        .iter()
        .map(|r| (r.us, r.event))
        .collect()
}

#[test]
fn unchanged_fixtures_reproduce_delayed_fast_and_missing() {
    let delayed = replay(DELAYED, 42).unwrap();
    assert_eq!(delayed.eager.timing.first_b_written_us, Some(20_000));
    assert_eq!(delayed.gated.timing.first_b_written_us, Some(80_000));
    for run in [&delayed.eager, &delayed.gated] {
        assert_eq!(run.timing.ready_us, Some(20_000));
        assert_eq!(run.timing.clear_receipt_us, Some(0));
        assert_eq!(run.timing.qualifying_ack_us, Some(80_000));
    }
    assert_eq!(delayed.added_wait_us, Some(60_000));
    assert_eq!(
        (delayed.eager.audit.verdict, delayed.eager.audit.code),
        (Fail, "early_write")
    );
    assert_eq!(delayed.eager.audit.early_by_us, Some(60_000));
    assert_eq!(
        (delayed.gated.audit.verdict, delayed.gated.audit.code),
        (Pass, "normal_release")
    );
    assert!(events(&delayed.gated).contains(&(680_000, Event::B1Played)));
    assert!(events(&delayed.eager).contains(&(620_000, Event::B1Played)));

    let fast = replay(FAST, 42).unwrap();
    assert_eq!(fast.added_wait_us, Some(0));
    for run in [&fast.eager, &fast.gated] {
        assert_eq!(run.timing.first_b_written_us, Some(60_000));
        assert_eq!(
            (run.audit.verdict, run.audit.code),
            (Pass, "normal_release")
        );
    }

    let missing = replay(MISSING, 42).unwrap();
    assert_eq!(missing.added_wait_us, None);
    assert_eq!(missing.eager.timing.first_b_written_us, Some(20_000));
    assert_eq!(
        (missing.eager.audit.verdict, missing.eager.audit.ack_seq),
        (Fail, None)
    );
    assert_eq!(missing.eager.audit.early_by_us, None);
    assert_eq!(missing.gated.timing.matching_ack_received_us, None);
    assert_eq!(missing.gated.timing.first_b_written_us, None);
    assert_eq!(missing.gated.timing.timeout_us, Some(120_000));
    assert_eq!(
        (missing.gated.audit.verdict, missing.gated.audit.code),
        (Pass, "safe_hold")
    );
    assert_eq!(
        missing.gated.audit.session_outcome,
        Some(Outcome::ClearTimeout)
    );
}

#[test]
fn delayed_clear_starts_its_budget_at_the_receipt() {
    let scenario = fixture(20_000, Some(100_000), "clear_write_delay_us = 30000\n");
    let replay = replay(scenario.as_bytes(), 42).unwrap();
    assert_eq!(replay.gated.timing.ready_us, Some(20_000));
    assert_eq!(replay.gated.timing.clear_receipt_us, Some(30_000));
    assert_eq!(replay.gated.timing.qualifying_ack_us, Some(130_000));
    assert_eq!(replay.gated.timing.first_b_written_us, Some(130_000));
    assert_eq!(replay.gated.timing.timeout_us, None);
    assert_eq!(replay.gated.audit.verdict, Pass);
    let missing = fixture(20_000, None, "clear_write_delay_us = 30000\n");
    assert_eq!(
        vt_lab::replay(missing.as_bytes(), 42)
            .unwrap()
            .gated
            .timing
            .timeout_us,
        Some(150_000)
    );
}

#[test]
fn expiry_wins_the_tie_and_late_ack_is_distinct_from_missing() {
    for ack in [119_999, 120_000, 120_001] {
        let run = replay(fixture(20_000, Some(ack), "").as_bytes(), 42)
            .unwrap()
            .gated;
        let timely = ack < 120_000;
        assert_eq!(run.timing.matching_ack_received_us, Some(ack));
        assert_eq!(run.timing.qualifying_ack_us, timely.then_some(ack));
        assert_eq!(run.timing.first_b_written_us, timely.then_some(ack));
        assert_eq!(run.timing.timeout_us, (!timely).then_some(120_000));
        assert_eq!(
            (run.audit.verdict, run.audit.code),
            (
                Pass,
                if timely {
                    "normal_release"
                } else {
                    "safe_hold"
                }
            )
        );
        if !timely {
            let observations = events(&run);
            let expire = observations
                .iter()
                .position(|&row| row == (320_000, Event::ClearTimeout))
                .unwrap();
            let rx = observations
                .iter()
                .position(|&row| row == (200_000 + ack, Event::ClearAckRx))
                .unwrap();
            assert!(expire < rx);
        }
    }
}

#[test]
fn equal_ticks_follow_insertion_order_and_ack_cancels_expiry_for_late_ready() {
    for tick in [0, 40_000] {
        for (order, first, second) in [
            ("ready_first", Event::ReadyB, Event::ClearAckRx),
            ("ack_first", Event::ClearAckRx, Event::ReadyB),
        ] {
            let scenario = fixture(tick, Some(tick), &format!("ready_order = \"{order}\"\n"));
            let run = replay(scenario.as_bytes(), 42).unwrap().gated;
            let observed: Vec<_> = events(&run)
                .into_iter()
                .filter(|(us, event)| {
                    *us == 200_000 + tick
                        && matches!(
                            event,
                            Event::ReadyB
                                | Event::ClearAckRx
                                | Event::StartB
                                | Event::FirstBWritten
                        )
                })
                .map(|(_, event)| event)
                .collect();
            assert_eq!(
                observed,
                [first, second, Event::StartB, Event::FirstBWritten]
            );
            assert_eq!(run.audit.verdict, Pass);
        }
    }
    let run = replay(fixture(200_000, Some(10_000), "").as_bytes(), 42)
        .unwrap()
        .gated;
    assert_eq!(run.timing.first_b_written_us, Some(200_000));
    assert_eq!(run.timing.timeout_us, None);
    assert_eq!(run.audit.verdict, Pass);
}

#[test]
fn peer_faults_preserve_causality_and_uniqueness() {
    let fault = "wrong_stream_ack_after_write_us = 10000\n\
                 duplicate_ack_after_write_us = 90000\nstale_a1_after_interrupt_us = 15000\n";
    let run = replay(fixture(20_000, Some(80_000), fault).as_bytes(), 42)
        .unwrap()
        .gated;
    let observed = events(&run);
    assert_eq!(run.timing.qualifying_ack_us, Some(80_000));
    assert_eq!(run.timing.first_b_written_us, Some(80_000));
    assert_eq!(run.audit.verdict, Pass);
    assert!(observed.contains(&(210_000, Event::OtherStreamAckRx)));
    assert!(observed.contains(&(215_000, Event::StaleA1)));
    assert!(observed.contains(&(290_000, Event::ClearAckRx)));
    assert_eq!(
        observed
            .iter()
            .filter(|(_, e)| *e == Event::FirstBWritten)
            .count(),
        1
    );
    assert_eq!(
        observed
            .iter()
            .filter(|(_, e)| *e == Event::ClearAckRx)
            .count(),
        2
    );

    let run = replay(
        fixture(20_000, None, "wrong_stream_ack_after_write_us = 10000\n").as_bytes(),
        42,
    )
    .unwrap()
    .gated;
    assert_eq!(run.audit.code, "safe_hold");
    assert_eq!(run.timing.qualifying_ack_us, None);
    assert_eq!(run.timing.first_b_written_us, None);

    for (extra, outcome) in [
        ("fail_clear_write = true\n", Outcome::ClearWriteFailed),
        ("close_after_interrupt_us = 10000\n", Outcome::Disconnected),
    ] {
        let case = fixture(
            20_000,
            Some(80_000),
            &format!("clear_write_delay_us = 30000\n{extra}"),
        );
        let comparison = replay(case.as_bytes(), 42).unwrap();
        for run in [&comparison.eager, &comparison.gated] {
            assert_eq!(run.audit.session_outcome, Some(outcome));
            assert_eq!(run.audit.verdict, Inconclusive);
            assert_eq!(run.timing.clear_receipt_us, None);
            assert_eq!(run.timing.matching_ack_received_us, None);
            assert_eq!(run.timing.first_b_written_us, None);
            assert_eq!(run.timing.timeout_us, None);
            let observed = events(run);
            assert!(!observed.iter().any(|(_, event)| matches!(
                event,
                Event::ClearWritten | Event::ClearAckRx | Event::StartB | Event::B1Written
            )));
            if outcome == Outcome::Disconnected {
                assert_eq!(
                    observed[observed.len() - 2..],
                    [(210_000, Event::PeerClosed), (210_000, Event::SessionEnd)]
                );
            }
        }
    }
}

#[test]
fn close_and_horizon_bound_peer_playback() {
    for (scenario, end, end_tick) in [
        (
            fixture(20_000, Some(80_000), "close_after_interrupt_us = 200000\n"),
            Outcome::Disconnected,
            400_000,
        ),
        (
            fixture(20_000, Some(80_000), "").replace("1500000", "400000"),
            Outcome::SessionTimeout,
            400_000,
        ),
    ] {
        let run = replay(scenario.as_bytes(), 42).unwrap().gated;
        assert_eq!(run.timing.first_b_written_us, Some(80_000));
        assert_eq!(run.audit.session_outcome, Some(end));
        assert_eq!(run.audit.verdict, Inconclusive);
        let observed = events(&run);
        assert_eq!(observed.last(), Some(&(end_tick, Event::SessionEnd)));
        assert!(
            !observed
                .iter()
                .any(|(_, event)| matches!(event, Event::B1Played | Event::StopWritten))
        );
    }
}

#[test]
fn original_matrix_checks_every_write_and_timeout() {
    let mut eager_totals = [0, 0];
    let mut gated_totals = [0, 0];
    for ready in [0, 20_000, 60_000, 100_000] {
        for ack in [Some(10_000), Some(40_000), Some(80_000), None] {
            let comparison = replay(fixture(ready, ack, "").as_bytes(), 42).unwrap();
            let exposed = ack.is_none_or(|ack| ready < ack);
            let timeout = ack.is_none().then_some(120_000);
            assert_eq!(comparison.eager.timing.first_b_written_us, Some(ready));
            assert_eq!(comparison.eager.timing.timeout_us, timeout);
            assert_eq!(
                comparison.eager.audit.verdict,
                if exposed { Fail } else { Pass }
            );
            assert_eq!(
                comparison.eager.audit.code,
                if exposed {
                    "early_write"
                } else {
                    "normal_release"
                }
            );
            assert_eq!(
                comparison.gated.timing.first_b_written_us,
                ack.map(|ack| ready.max(ack))
            );
            assert_eq!(comparison.gated.timing.timeout_us, timeout);
            assert_eq!(comparison.gated.audit.verdict, Pass);
            assert_eq!(
                comparison.gated.audit.code,
                if ack.is_none() {
                    "safe_hold"
                } else {
                    "normal_release"
                }
            );
            eager_totals[usize::from(exposed)] += 1;
            gated_totals[usize::from(ack.is_none())] += 1;
        }
    }
    assert_eq!(eager_totals, [6, 10]);
    assert_eq!(gated_totals, [12, 4]);
}

fn seeded_sweep(seed: u64) -> Vec<String> {
    let mut state = seed;
    let mut next = || {
        // SplitMix64. Wrapping applies only to the generator, never to event time.
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    };
    (0..16)
        .map(|_| {
            let receipt = next() % 30_000;
            let ack = 40_000 + next() % 30_000;
            let duplicate = ack + next() % 10_000;
            let wrong = next() % 10_000;
            let stale = next() % 30_000;
            fixture(
                20_000,
                Some(ack),
                &format!(
                    "clear_write_delay_us = {receipt}\nwrong_stream_ack_after_write_us = {wrong}\n\
             duplicate_ack_after_write_us = {duplicate}\nstale_a1_after_interrupt_us = {stale}\n"
                ),
            )
        })
        .collect()
}

fn compare_repeat(reference: &Run, other: &Run) {
    if reference.trace != other.trace {
        let left = String::from_utf8_lossy(&reference.trace);
        let right = String::from_utf8_lossy(&other.trace);
        let lines = left.lines().count().max(right.lines().count());
        let mismatch = (0..lines)
            .find(|&i| left.lines().nth(i) != right.lines().nth(i))
            .unwrap();
        panic!(
            "{} first different row {}: {:?} vs {:?}",
            reference.producer,
            mismatch + 1,
            left.lines().nth(mismatch),
            right.lines().nth(mismatch)
        );
    }
    assert_eq!(reference.trace_sha256, other.trace_sha256);
    let signature = |run: &Run| {
        (
            run.audit.verdict,
            run.audit.code,
            run.audit.witness_seq,
            run.audit.ack_seq,
            run.audit.early_by_us,
            run.audit.decision_seq,
        )
    };
    assert_eq!(signature(reference), signature(other));
}

#[test]
fn seeded_sweep_and_one_hundred_repeats_are_deterministic() {
    let sweep = seeded_sweep(42);
    assert_eq!(sweep, seeded_sweep(42));
    assert_ne!(sweep, seeded_sweep(43));
    for scenario in &sweep {
        let run = replay(scenario.as_bytes(), 42).unwrap();
        assert_eq!(
            (run.eager.audit.verdict, run.gated.audit.verdict),
            (Fail, Pass)
        );
    }
    let input = sweep[0].as_bytes();
    let reference = replay(input, 42).unwrap();
    for _ in 0..100 {
        let other = replay(input, 42).unwrap();
        compare_repeat(&reference.eager, &other.eager);
        compare_repeat(&reference.gated, &other.gated);
    }
    let same_fixture_other_seed = replay(input, 43).unwrap();
    compare_repeat(&reference.eager, &same_fixture_other_seed.eager);
    compare_repeat(&reference.gated, &same_fixture_other_seed.gated);
    assert_eq!(same_fixture_other_seed.seed, 43);
}

#[test]
fn validates_version_clock_deadline_timing_and_input_bounds() {
    let base = std::str::from_utf8(DELAYED).unwrap();
    for (from, to) in [
        ("version = 1", "version = 2"),
        ("virtual_us", "wall"),
        ("clear_deadline_us = 120000", "clear_deadline_us = 120001"),
        ("stop_at_us = 1500000", "stop_at_us = 199999"),
        (
            "ready_after_interrupt_us = 20000",
            "ready_after_interrupt_us = -1",
        ),
        (
            "ready_after_interrupt_us = 20000",
            "ready_after_interrupt_us = 1400000",
        ),
    ] {
        assert!(Scenario::parse(base.replace(from, to).as_bytes()).is_err());
    }
    assert!(
        Scenario::parse(
            fixture(20_000, Some(80_000), "duplicate_ack_after_write_us = 5\n").as_bytes()
        )
        .is_err()
    );
    assert!(Scenario::parse(fixture(20_000, Some(80_000), "unknown = true\n").as_bytes()).is_err());
    assert!(matches!(
        Scenario::parse(&vec![b' '; vt_lab::MAX_SCENARIO_BYTES + 1]),
        Err(Error::ScenarioTooLarge)
    ));
    let overflow = fixture(0, None, "clear_write_delay_us = 9223372036854775807\n")
        .replace("200000", "9223372036854775806")
        .replace("1500000", "9223372036854775807");
    assert!(matches!(
        Scenario::parse(overflow.as_bytes()),
        Err(Error::TickOverflow)
    ));
}
