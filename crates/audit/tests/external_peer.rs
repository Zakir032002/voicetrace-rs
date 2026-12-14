use vt_audit::{
    Verdict,
    peer::{Report, evaluate},
};
use vt_trace::peer::{End, Event, Evidence, MAX_OBSERVATIONS, Problem, Turn};

const B: Event = Event::AudioRx {
    turn: Turn::B,
    bytes: 160,
};
const A: Event = Event::AudioRx {
    turn: Turn::A,
    bytes: 160,
};
const UNKNOWN: Event = Event::AudioRx {
    turn: Turn::Unknown,
    bytes: 160,
};

fn report(fixture: bool, end: End, events: &[(u64, Event)]) -> Report {
    let mut evidence = Evidence::new(fixture);
    evidence.end = end;
    for &(us, event) in events {
        evidence.observe(us, event);
    }
    evaluate(&evidence)
}

fn complete(events: &[(u64, Event)]) -> Report {
    let mut rows = vec![(0, Event::MediaTrigger), (1, Event::ClearRx)];
    rows.extend_from_slice(events);
    report(true, End::WindowComplete, &rows)
}

fn expect(report: &Report, verdict: Verdict, code: &str) {
    assert_eq!((report.verdict, report.code), (verdict, code));
}

#[test]
fn received_order_uses_sequence_even_when_ticks_tie() {
    let early = complete(&[(20, B), (80, Event::AckBegin), (81, Event::AckDone)]);
    expect(&early, Verdict::Fail, "observed_before_ack");
    assert_eq!(early.early_by_us, Some(60));
    let tied = complete(&[(80, B), (80, Event::AckBegin), (80, Event::AckDone)]);
    expect(&tied, Verdict::Fail, "observed_before_ack");
    assert_eq!(tied.early_by_us, Some(0));
    let after = complete(&[(80, Event::AckBegin), (80, Event::AckDone), (80, B)]);
    expect(&after, Verdict::Pass, "observed_after_ack");
    assert_eq!(after.early_by_us, None);
    let withheld = complete(&[(20, B)]);
    expect(&withheld, Verdict::Fail, "observed_before_ack");
    assert_eq!(withheld.early_by_us, None);
}

#[test]
fn send_overlap_failed_write_and_silence_are_inconclusive() {
    let overlap = complete(&[(80, Event::AckBegin), (80, B), (80, Event::AckDone)]);
    expect(&overlap, Verdict::Inconclusive, "ack_send_overlap");
    let failed = report(
        true,
        End::WriteFailed,
        &[
            (0, Event::MediaTrigger),
            (1, Event::ClearRx),
            (20, Event::AckBegin),
            (21, Event::AckFailed),
            (22, B),
        ],
    );
    expect(&failed, Verdict::Inconclusive, "ack_write_failed");
    assert_eq!(failed.witness.ack_done, None);
    expect(
        &complete(&[(80, Event::AckBegin), (81, Event::AckDone)]),
        Verdict::Inconclusive,
        "no_b_observed",
    );
    expect(&complete(&[]), Verdict::Inconclusive, "no_b_observed");
}

#[test]
fn protocol_failures_take_priority_without_attributing_order() {
    for problem in [Problem::MissingStreamId, Problem::WrongStreamId] {
        let observed = report(
            true,
            End::WindowComplete,
            &[
                (0, Event::MediaTrigger),
                (1, Event::ProtocolError { problem }),
                (20, B),
            ],
        );
        expect(&observed, Verdict::Fail, problem.code());
        assert_eq!(observed.ordering.verdict, Verdict::Inconclusive);
        assert_eq!(observed.counts.b, 1);
        assert!(observed.witness.clear_rx.is_none());
        assert_eq!(
            observed.counts.missing_stream_id,
            u64::from(problem == Problem::MissingStreamId)
        );
        assert_eq!(
            observed.counts.wrong_stream_id,
            u64::from(problem == Problem::WrongStreamId)
        );
    }
}

#[test]
fn unknown_turn_missing_trigger_second_clear_and_disconnect_cannot_pass() {
    let safe_order = [
        (0, Event::MediaTrigger),
        (1, Event::ClearRx),
        (80, Event::AckBegin),
        (81, Event::AckDone),
        (82, B),
    ];
    expect(
        &report(true, End::WindowComplete, &safe_order[1..]),
        Verdict::Inconclusive,
        "missing_trigger",
    );
    expect(
        &report(false, End::WindowComplete, &safe_order),
        Verdict::Inconclusive,
        "unknown_turn",
    );
    expect(
        &report(true, End::Disconnected, &safe_order),
        Verdict::Inconclusive,
        "truncated_evidence",
    );
    let unknown = complete(&[
        (2, UNKNOWN),
        (80, Event::AckBegin),
        (81, Event::AckDone),
        (82, B),
    ]);
    expect(&unknown, Verdict::Inconclusive, "unknown_turn");
    assert_eq!(unknown.counts.pre_ack_audio, 1);
    let overlap = complete(&[
        (2, Event::AdditionalClearRx),
        (80, Event::AckBegin),
        (81, Event::AckDone),
        (82, B),
    ]);
    expect(&overlap, Verdict::Inconclusive, "ambiguous_clear");
}

#[test]
fn dropped_reversed_or_incomplete_witnesses_cannot_pass() {
    let mut evidence = Evidence::new(true);
    evidence.end = End::WindowComplete;
    evidence.observe(0, Event::MediaTrigger);
    evidence.observe(0, Event::ClearRx);
    evidence.observe(1, Event::AckBegin);
    evidence.observe(2, Event::AckDone);
    evidence.observe(3, B);
    for _ in 0..(MAX_OBSERVATIONS - 5) {
        evidence.observe(4, A);
    }
    expect(&evaluate(&evidence), Verdict::Pass, "observed_after_ack");
    evidence.observe(5, A);
    assert_eq!(evidence.rows().len(), MAX_OBSERVATIONS);
    let dropped = evaluate(&evidence);
    assert_eq!(dropped.dropped, 1);
    expect(&dropped, Verdict::Inconclusive, "truncated_evidence");
    expect(
        &complete(&[(80, Event::AckBegin), (79, Event::AckDone), (82, B)]),
        Verdict::Inconclusive,
        "truncated_evidence",
    );
    expect(
        &complete(&[(80, Event::AckBegin), (82, B)]),
        Verdict::Inconclusive,
        "incomplete_ack_evidence",
    );
}

#[test]
fn premature_playout_or_a_cancelled_marker_cannot_silently_pass() {
    let mut rows = vec![
        (80, Event::AckBegin),
        (81, Event::AckDone),
        (82, B),
        (
            83,
            Event::CheckpointRx {
                marker: 1,
                earliest_send_us: 200,
            },
        ),
    ];
    rows.push((84, Event::MarkerSent { marker: 1 }));
    expect(
        &complete(&rows),
        Verdict::Inconclusive,
        "invalid_playout_evidence",
    );
    rows.pop();
    rows.push((200, Event::MarkerSent { marker: 1 }));
    expect(&complete(&rows), Verdict::Pass, "observed_after_ack");
    rows.insert(4, (150, Event::MarkerCancelled { marker: 1 }));
    expect(
        &complete(&rows),
        Verdict::Inconclusive,
        "invalid_playout_evidence",
    );
}
