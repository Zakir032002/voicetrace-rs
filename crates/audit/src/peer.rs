//! Evaluate peer observations without inferring application state.

mod multi;
pub use multi::{Cycle, CycleWitness, MultiReport, evaluate_two};

use std::collections::BTreeMap;

use serde::Serialize;
use vt_trace::peer::{End, Event, Evidence, Point, Problem, Turn};

use crate::Verdict;

#[derive(Default, Serialize)]
pub struct Counts {
    pub a: u64,
    pub b: u64,
    pub unknown: u64,
    pub checkpoints: u64,
    pub clear: u64,
    pub missing_stream_id: u64,
    pub wrong_stream_id: u64,
    pub invalid_messages: u64,
    pub pre_ack_audio: u64,
}

#[derive(Default, Serialize)]
pub struct Witness {
    pub clear_rx: Option<Point>,
    pub first_b_rx: Option<Point>,
    pub ack_begin: Option<Point>,
    pub ack_done: Option<Point>,
}

#[derive(Clone, Copy, Serialize)]
pub struct Finding {
    pub verdict: Verdict,
    pub code: &'static str,
}

impl Finding {
    const fn of(verdict: Verdict, code: &'static str) -> Self {
        Self { verdict, code }
    }
}

#[derive(Serialize)]
pub struct Report {
    pub source: &'static str,
    pub verdict: Verdict,
    pub code: &'static str,
    pub dropped: u64,
    pub counts: Counts,
    pub witness: Witness,
    pub early_by_us: Option<u64>,
    pub protocol: Finding,
    pub ordering: Finding,
    pub termination: End,
}

#[derive(Default)]
struct Facts {
    counts: Counts,
    witness: Witness,
    trigger: bool,
    ack_failed: bool,
    invalid_playout: bool,
    ambiguous_ack: bool,
    first_problem: Option<Problem>,
}

fn scan(evidence: &Evidence, accepts_c: bool) -> Facts {
    let mut facts = Facts::default();
    let mut pending_markers = BTreeMap::new();
    for row in evidence.rows() {
        match row.event {
            Event::MediaTrigger => facts.trigger = true,
            Event::AudioRx { turn, .. } => {
                if facts.witness.clear_rx.is_some() && facts.witness.ack_begin.is_none() {
                    facts.counts.pre_ack_audio += 1;
                }
                match turn {
                    Turn::A => facts.counts.a += 1,
                    Turn::B => {
                        facts.counts.b += 1;
                        facts.witness.first_b_rx.get_or_insert(row.at);
                    }
                    Turn::C if accepts_c => {}
                    Turn::C | Turn::Unknown => facts.counts.unknown += 1,
                }
            }
            Event::CheckpointRx {
                marker,
                earliest_send_us,
            } => {
                facts.counts.checkpoints += 1;
                facts.invalid_playout |= earliest_send_us < row.at.us
                    || pending_markers.insert(marker, earliest_send_us).is_some();
            }
            Event::MarkerSent { marker } => {
                facts.invalid_playout |= pending_markers
                    .remove(&marker)
                    .is_none_or(|due| row.at.us < due);
            }
            Event::MarkerCancelled { marker } => {
                facts.invalid_playout |= pending_markers
                    .remove(&marker)
                    .is_none_or(|due| row.at.us > due);
            }
            Event::ClearRx => {
                facts.counts.clear += 1;
                facts.witness.clear_rx.get_or_insert(row.at);
            }
            Event::AdditionalClearRx => facts.counts.clear += 1,
            Event::AckBegin => {
                facts.ambiguous_ack |= facts.witness.ack_begin.is_some();
                facts.witness.ack_begin.get_or_insert(row.at);
            }
            Event::AckDone => {
                facts.ambiguous_ack |= facts.witness.ack_done.is_some();
                facts.witness.ack_done.get_or_insert(row.at);
            }
            Event::AckFailed => facts.ack_failed = true,
            Event::ProtocolError { problem } => {
                facts.first_problem.get_or_insert(problem);
                match problem {
                    Problem::MissingStreamId => facts.counts.missing_stream_id += 1,
                    Problem::WrongStreamId => facts.counts.wrong_stream_id += 1,
                    _ => facts.counts.invalid_messages += 1,
                }
            }
            _ => {}
        }
    }

    facts
}

fn protocol(evidence: &Evidence, facts: &Facts) -> Finding {
    facts.first_problem.map_or_else(
        || {
            if evidence.end == End::WindowComplete && evidence.dropped() == 0 {
                Finding::of(Verdict::Pass, "no_protocol_violation_observed")
            } else {
                Finding::of(Verdict::Inconclusive, "incomplete_protocol_capture")
            }
        },
        |problem| Finding::of(Verdict::Fail, problem.code()),
    )
}

pub fn evaluate(evidence: &Evidence) -> Report {
    let facts = scan(evidence, false);
    let protocol = protocol(evidence, &facts);
    let (ordering, early_by_us) = ordering(evidence, &facts);
    let finding = if protocol.verdict == Verdict::Fail {
        protocol
    } else {
        ordering
    };
    Report {
        source: "external_loopback",
        verdict: finding.verdict,
        code: finding.code,
        dropped: evidence.dropped(),
        counts: facts.counts,
        witness: facts.witness,
        early_by_us,
        protocol,
        ordering,
        termination: evidence.end,
    }
}

fn ordering(evidence: &Evidence, facts: &Facts) -> (Finding, Option<u64>) {
    let inconclusive = |code| (Finding::of(Verdict::Inconclusive, code), None);
    if facts.first_problem.is_some() {
        return inconclusive("protocol_error");
    }
    if facts.ack_failed {
        return inconclusive("ack_write_failed");
    }
    if !ledger_intact(evidence) {
        return inconclusive("truncated_evidence");
    }
    if !facts.trigger {
        return inconclusive("missing_trigger");
    }
    if evidence.end != End::WindowComplete {
        return inconclusive("truncated_evidence");
    }
    if facts.invalid_playout {
        return inconclusive("invalid_playout_evidence");
    }
    if facts.counts.clear > 1 {
        return inconclusive("ambiguous_clear");
    }
    if facts.ambiguous_ack {
        return inconclusive("ambiguous_ack");
    }
    if !evidence.fixture || facts.counts.unknown != 0 {
        return inconclusive("unknown_turn");
    }
    let Witness {
        first_b_rx: Some(b),
        ..
    } = facts.witness
    else {
        return inconclusive("no_b_observed");
    };
    let Witness {
        clear_rx: Some(clear),
        ack_begin,
        ack_done,
        ..
    } = facts.witness
    else {
        return inconclusive("no_clear_observed");
    };
    if b.seq <= clear.seq {
        return inconclusive("b_before_clear");
    }
    match (ack_begin, ack_done) {
        (Some(begin), Some(done)) if clear.seq < begin.seq && begin.seq < done.seq => {
            if b.seq < begin.seq {
                (
                    Finding::of(Verdict::Fail, "observed_before_ack"),
                    Some(begin.us - b.us),
                )
            } else if done.seq < b.seq {
                (Finding::of(Verdict::Pass, "observed_after_ack"), None)
            } else {
                inconclusive("ack_send_overlap")
            }
        }
        (None, None) => (Finding::of(Verdict::Fail, "observed_before_ack"), None),
        _ => inconclusive("incomplete_ack_evidence"),
    }
}

fn ledger_intact(evidence: &Evidence) -> bool {
    let rows = evidence.rows();
    evidence.dropped() == 0
        && rows
            .iter()
            .enumerate()
            .all(|(i, row)| row.at.seq == i as u64 + 1)
        && rows.windows(2).all(|pair| pair[0].at.us <= pair[1].at.us)
}
