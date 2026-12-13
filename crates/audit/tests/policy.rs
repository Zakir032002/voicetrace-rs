use std::num::NonZeroU64;

use vt_audit::{Verdict, check};
use vt_trace::{Event::*, Outcome, Recorder, Source};

fn prefix(clear_us: u64) -> Recorder {
    let mut trace = Recorder::new(Source::Synthetic, NonZeroU64::MIN, 64);
    for (us, event) in [
        (0, SessionStarted),
        (1, A1Written),
        (2, Interrupt),
        (2, ClearRequested),
        (clear_us, ClearWritten),
    ] {
        trace.observe(us, event);
    }
    trace
}

fn report(trace: Recorder, us: u64, outcome: Outcome) -> vt_audit::Report {
    let mut bytes = Vec::new();
    trace.finish(us, outcome).write(&mut bytes).unwrap();
    check(bytes.as_slice())
}

#[test]
fn complete_session_without_a_stop_does_not_pass() {
    let mut trace = prefix(3);
    for (us, event) in [
        (4, ReadyB),
        (5, ClearAckRx),
        (5, StartB),
        (5, FirstBWritten),
        (6, B1Written),
        (7, B1Played),
        (8, PeerClosed),
    ] {
        trace.observe(us, event);
    }
    let report = report(trace, 8, Outcome::Completed);
    assert_eq!(
        (report.verdict, report.code),
        (Verdict::Fail, "incomplete_exchange")
    );
}

#[test]
fn late_timer_preserves_observation_time_and_logical_expiry() {
    let mut trace = prefix(3);
    trace.observe(20_002, ReadyB);
    trace.timeout(121_000, 120_003);
    let report = report(trace, 121_001, Outcome::ClearTimeout);
    assert_eq!((report.verdict, report.code), (Verdict::Pass, "safe_hold"));
    assert_eq!(report.session_outcome, Some(Outcome::ClearTimeout));
}

#[test]
fn a_timeout_claim_without_the_observation_is_inconclusive() {
    let report = report(prefix(3), 120_003, Outcome::ClearTimeout);
    assert_eq!(
        (report.verdict, report.code),
        (Verdict::Inconclusive, "unverified_timeout")
    );
}

#[test]
fn deadline_overflow_precedes_an_apparent_early_write() {
    let mut trace = prefix(u64::MAX);
    trace.observe(u64::MAX, FirstBWritten);
    let report = report(trace, u64::MAX, Outcome::Disconnected);
    assert_eq!(
        (report.verdict, report.code),
        (Verdict::Inconclusive, "deadline_overflow")
    );
    assert_eq!(report.witness_seq, None);
}

#[test]
fn premature_decision_without_receipt_stays_a_decision_failure() {
    let mut trace = prefix(3);
    trace.observe(20_002, ReadyB);
    trace.observe(20_002, StartB);
    trace.observe(20_002, ClearAckRx);
    let report = report(trace, 20_003, Outcome::Disconnected);
    assert_eq!(
        (report.verdict, report.code),
        (Verdict::Fail, "early_start")
    );
    assert_eq!(
        (
            report.witness_seq,
            report.decision_seq,
            report.ack_seq,
            report.early_by_us
        ),
        (Some(7), Some(7), Some(8), Some(0))
    );
}

#[test]
fn duplicate_receipt_fails_even_with_timely_ack() {
    let mut trace = prefix(3);
    for event in [ReadyB, ClearAckRx, StartB, FirstBWritten, FirstBWritten] {
        trace.observe(20_002, event);
    }
    let report = report(trace, 20_003, Outcome::Disconnected);
    assert_eq!(
        (report.verdict, report.code),
        (Verdict::Fail, "duplicate_first_b_written")
    );
}
