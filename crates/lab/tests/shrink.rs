use vt_audit::Verdict;
use vt_lab::shrink::{Error, Finding, Termination, reduce};
use vt_trace::{Event, Outcome};

const NOISY: &[u8] = include_bytes!("../../../fixtures/noisy.toml");
const MINIMAL: &[u8] = include_bytes!("../../../fixtures/delayed.toml");
const FAST: &[u8] = include_bytes!("../../../fixtures/fast.toml");
const MISSING: &[u8] = include_bytes!("../../../fixtures/missing.toml");

fn verified(input: &[u8], budget: usize) -> (Finding, Vec<u8>) {
    let reduction = reduce(input, 42, budget).unwrap();
    let reduced = reduction.reduced_bytes().to_vec();
    (reduction.verify_exports(input, &reduced).unwrap(), reduced)
}

#[test]
fn all_three_real_noise_events_can_be_deleted_without_changing_the_failure() {
    let (finding, reduced) = verified(NOISY, 250);
    let fields = [
        "stale_a1_after_interrupt_us",
        "wrong_stream_ack_after_write_us",
        "duplicate_ack_after_write_us",
    ];
    assert_eq!(finding.stats.original_input_count, fields.len());
    assert_eq!(finding.stats.reduced_input_count, 0);
    assert_eq!(finding.stats.removed, fields);
    assert_eq!(finding.stats.termination, Termination::OneMinimal);
    assert_eq!(finding.stats.attempts, 1);

    let mut before: toml::Table = toml::from_str(std::str::from_utf8(NOISY).unwrap()).unwrap();
    for field in fields {
        before.remove(field).unwrap();
    }
    let after: toml::Table = toml::from_str(std::str::from_utf8(&reduced).unwrap()).unwrap();
    assert_eq!(before, after);

    for run in [
        &finding.original.comparison.eager,
        &finding.original.comparison.gated,
    ] {
        let trace = vt_trace::read(run.trace.as_slice()).unwrap();
        for (event, us) in [
            (Event::StaleA1, 205_000),
            (Event::OtherStreamAckRx, 210_000),
            (Event::ClearAckRx, 290_000),
        ] {
            assert!(
                trace
                    .rows()
                    .iter()
                    .any(|row| row.event == event && row.us == us)
            );
        }
        assert_eq!(
            trace
                .rows()
                .iter()
                .filter(|row| row.event == Event::ClearAckRx)
                .count(),
            2
        );
    }
    for experiment in [&finding.original, &finding.reduced] {
        let comparison = &experiment.comparison;
        let eager = &comparison.eager;
        let gated = &comparison.gated;
        assert_eq!(eager.audit.verdict, Verdict::Fail);
        assert_eq!(eager.audit.code, "early_write");
        assert_eq!(gated.audit.verdict, Verdict::Pass);
        assert_eq!(gated.audit.code, "normal_release");
        assert_eq!(eager.audit.session_outcome, Some(Outcome::Completed));
        assert_eq!(gated.audit.session_outcome, Some(Outcome::Completed));
        assert_eq!(eager.timing.first_b_written_us, Some(20_000));
        assert_eq!(gated.timing.first_b_written_us, Some(80_000));
        assert_eq!(eager.timing.qualifying_ack_us, Some(80_000));
        assert_eq!(gated.timing.qualifying_ack_us, Some(80_000));
        assert_eq!(eager.audit.early_by_us, Some(60_000));
        assert_eq!(comparison.added_wait_us, Some(60_000));
    }
    assert_ne!(
        finding.original.eager_order.first_b_seq,
        finding.reduced.eager_order.first_b_seq
    );
    assert_ne!(
        finding.original.comparison.eager.trace_sha256,
        finding.reduced.comparison.eager.trace_sha256
    );
    assert_ne!(
        finding.original.comparison.gated.trace_sha256,
        finding.reduced.comparison.gated.trace_sha256
    );
    let trace = vt_trace::read(finding.reduced.comparison.eager.trace.as_slice()).unwrap();
    assert_eq!(
        trace
            .rows()
            .iter()
            .filter(|row| row.event == Event::ClearAckRx)
            .count(),
        1
    );
    assert!(
        !trace
            .rows()
            .iter()
            .any(|row| matches!(row.event, Event::StaleA1 | Event::OtherStreamAckRx))
    );
}

#[test]
fn a_zero_budget_keeps_a_verified_case_and_already_minimal_needs_no_trials() {
    let (finding, reduced) = verified(NOISY, 0);
    assert_eq!(reduced, NOISY);
    assert_eq!(finding.stats.termination, Termination::BudgetExhausted);
    assert_eq!(finding.stats.minimality, "unknown");
    assert_eq!(finding.stats.attempts, 0);
    assert_eq!(finding.stats.retained.len(), 3);
    assert_eq!(
        finding.original.comparison.eager.trace_sha256,
        finding.reduced.comparison.eager.trace_sha256
    );

    let (finding, reduced) = verified(MINIMAL, 0);
    assert_eq!(reduced, MINIMAL);
    assert_eq!(finding.stats.termination, Termination::OneMinimal);
    assert_eq!(finding.stats.attempts, 0);
}

#[test]
fn clean_missing_late_inconclusive_and_invalid_inputs_cannot_be_reduced() {
    let text = std::str::from_utf8(MINIMAL).unwrap();
    let late = text.replace(
        "clear_ack_after_write_us = 80000",
        "clear_ack_after_write_us = 120001",
    );
    let incomplete =
        format!("{text}\nclose_after_interrupt_us = 1000\nclear_write_delay_us = 2000\n");
    for input in [FAST, MISSING, late.as_bytes(), incomplete.as_bytes()] {
        assert!(matches!(
            reduce(input, 42, 250),
            Err(Error::UnsupportedBaseline)
        ));
    }
    assert!(matches!(
        reduce(b"invalid TOML", 42, 250),
        Err(Error::Replay(_))
    ));
}

#[test]
fn same_tick_requires_a_write_before_the_qualifying_ack_by_sequence() {
    let text = std::str::from_utf8(MINIMAL).unwrap();
    let immediate_ack = text.replace(
        "clear_ack_after_write_us = 80000",
        "clear_ack_after_write_us = 0",
    );
    let tied = format!(
        "{immediate_ack}\nclear_write_delay_us = 30000\nstale_a1_after_interrupt_us = 5000\n"
    );
    let (finding, _) = verified(tied.as_bytes(), 250);
    for experiment in [&finding.original, &finding.reduced] {
        assert_eq!(experiment.comparison.eager.audit.early_by_us, Some(0));
        assert_eq!(
            experiment.comparison.eager.timing.first_b_written_us,
            Some(30_000)
        );
        assert_eq!(
            experiment.comparison.eager.timing.qualifying_ack_us,
            Some(30_000)
        );
        assert!(
            experiment.eager_order.first_b_seq.unwrap()
                < experiment.eager_order.qualifying_ack_seq.unwrap()
        );
        assert_eq!(experiment.comparison.added_wait_us, Some(0));
    }

    let decision_only = text.replace(
        "clear_ack_after_write_us = 80000",
        "clear_ack_after_write_us = 20000",
    );
    let replayed = vt_lab::replay(decision_only.as_bytes(), 42).unwrap();
    assert_eq!(replayed.eager.audit.code, "early_start");
    assert!(matches!(
        reduce(decision_only.as_bytes(), 42, 250),
        Err(Error::UnsupportedBaseline)
    ));
}

#[test]
fn verification_rejects_different_exported_bytes() {
    let reduction = reduce(NOISY, 42, 250).unwrap();
    assert!(matches!(
        reduction.verify_exports(NOISY, NOISY),
        Err(Error::ChangedExport)
    ));
}
