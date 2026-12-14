//! Offline validation over public observations. No session or decision-engine dependency.

pub mod peer;

use std::{fmt, io::Read};

use serde::Serialize;
use vt_trace::{Event, Outcome, Row, Source, Trace};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

impl Verdict {
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Pass => 0,
            Self::Fail => 1,
            Self::Inconclusive => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Inconclusive => "INCONCLUSIVE",
        }
    }
}

#[derive(Debug, Eq, PartialEq, Serialize)]
pub struct Report {
    pub verdict: Verdict,
    pub code: &'static str,
    pub source: Option<Source>,
    pub session_outcome: Option<Outcome>,
    pub witness_seq: Option<u64>,
    pub ack_seq: Option<u64>,
    pub early_by_us: Option<u64>,
    pub decision_seq: Option<u64>,
}

impl Report {
    pub fn invalid(code: &'static str) -> Self {
        Self {
            verdict: Verdict::Inconclusive,
            code,
            source: None,
            session_outcome: None,
            witness_seq: None,
            ack_seq: None,
            early_by_us: None,
            decision_seq: None,
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.verdict.label(), self.code)?;
        if let Some(source) = self.source {
            write!(f, " | {source:?}")?;
        }
        if let Some(witness) = self.witness_seq {
            let label = match self.code {
                "early_write" => "receipt",
                "early_start" => "authorization",
                _ => "event",
            };
            write!(f, " | {label} #{witness}")?;
        }
        if let (Some(ack), Some(gap)) = (self.ack_seq, self.early_by_us) {
            write!(f, " | acknowledgement #{ack} | {gap} us exposure")?;
        }
        if let Some(decision) = self.decision_seq
            && Some(decision) != self.witness_seq
        {
            write!(f, " | premature authorization #{decision}")?;
        }
        if let Some(outcome) = self.session_outcome {
            write!(f, " | session {outcome:?}")?;
        }
        Ok(())
    }
}

pub fn check(reader: impl Read) -> Report {
    match vt_trace::read(reader) {
        Ok(trace) => evaluate(&trace),
        Err(error) => Report::invalid(error.code()),
    }
}

#[derive(Default)]
struct Evidence {
    a1: bool,
    interrupted: bool,
    requested: bool,
    clear: Option<Row>,
    ready: bool,
    ack: bool,
    timed_out: Option<Row>,
    start: Option<Row>,
    first_write: bool,
    b1_written: bool,
    b1_played: bool,
    stop: bool,
    closed: bool,
    uncertain: Option<Row>,
    early_decision: Option<Row>,
    early_receipt: Option<Row>,
    first_finding: Option<(&'static str, Row)>,
}

impl Evidence {
    fn note(&mut self, code: &'static str, row: Row) {
        self.first_finding.get_or_insert((code, row));
    }

    fn observe(&mut self, row: Row, budget: u64) {
        let deadline = self.clear.map(|receipt| receipt.us + budget);
        let permitted = self.ready && self.ack && self.timed_out.is_none() && !self.closed;
        match row.event {
            Event::A1Written if !self.a1 && !self.interrupted && !self.closed => self.a1 = true,
            Event::Interrupt if self.a1 && !self.interrupted && !self.closed => {
                self.interrupted = true
            }
            Event::ClearRequested if self.interrupted && !self.requested && !self.closed => {
                self.requested = true
            }
            Event::ClearWritten if self.requested && self.clear.is_none() && !self.closed => {
                self.clear = Some(row)
            }
            Event::ReadyB if self.interrupted && !self.closed => self.ready = true,
            Event::ClearAckRx
                if self.timed_out.is_none()
                    && !self.closed
                    && deadline.is_some_and(|deadline| row.us < deadline) =>
            {
                self.ack = true;
            }
            Event::StartB => {
                if self.start.is_some() {
                    self.note("duplicate_start", row);
                }
                if !permitted {
                    self.early_decision.get_or_insert(row);
                    self.note("early_start", row);
                }
                self.start.get_or_insert(row);
            }
            Event::FirstBWritten => {
                if self.first_write {
                    self.note("duplicate_first_b_written", row);
                }
                if !permitted {
                    self.early_receipt.get_or_insert(row);
                } else if self.start.is_none() {
                    self.note("write_without_start", row);
                }
                self.first_write = true;
            }
            Event::ClearTimeout
                if !self.ack
                    && self.timed_out.is_none()
                    && !self.closed
                    && deadline == Some(row.deadline_at_us.unwrap_or(row.us)) =>
            {
                self.timed_out = Some(row);
            }
            Event::ClearTimeout => self.note("invalid_timeout", row),
            Event::B1Written if self.first_write && !self.b1_written && !self.closed => {
                self.b1_written = true
            }
            Event::B1Played if self.b1_written && !self.b1_played && !self.closed => {
                self.b1_played = true
            }
            Event::StopWritten if self.b1_played && !self.stop && !self.closed => self.stop = true,
            Event::PeerClosed if !self.closed => self.closed = true,
            Event::ClearWriteUnknown | Event::BWriteUnknown => {
                self.uncertain.get_or_insert(row);
            }
            Event::SessionStarted
            | Event::SessionEnd
            | Event::A1Played
            | Event::StaleA1
            | Event::IgnoredMarker
            | Event::OtherStreamAckRx
            | Event::ClearAckRx
            | Event::ReadyB => {}
            _ => self.note("unexpected_event_order", row),
        }
    }
}

fn evaluate(trace: &Trace) -> Report {
    let rows = trace.rows();
    let budget = trace.header().deadline_us;
    if rows
        .iter()
        .any(|row| row.event == Event::ClearWritten && row.us.checked_add(budget).is_none())
    {
        return Report::invalid("deadline_overflow");
    }

    let mut evidence = Evidence::default();
    for &row in rows {
        evidence.observe(row, budget);
    }
    let end = rows.last().expect("validated session end");
    let mut report = Report {
        verdict: Verdict::Inconclusive,
        code: "incomplete_session",
        source: Some(trace.header().source),
        session_outcome: end.outcome,
        witness_seq: None,
        ack_seq: None,
        early_by_us: None,
        decision_seq: evidence.early_decision.map(|row| row.seq),
    };

    // A confirmed early write is the strongest witness even when the
    // authorization was already premature or the socket subsequently failed.
    let finding = evidence
        .early_receipt
        .map(|row| ("early_write", row))
        .or(evidence.first_finding);
    if let Some((code, witness)) = finding {
        report.verdict = Verdict::Fail;
        report.code = code;
        report.witness_seq = Some(witness.seq);
        if matches!(code, "early_write" | "early_start")
            && let Some(clear) = evidence.clear
            && let Some(ack) = rows
                .iter()
                .find(|row| row.event == Event::ClearAckRx && row.seq > witness.seq.max(clear.seq))
        {
            report.ack_seq = Some(ack.seq);
            report.early_by_us = Some(ack.us - witness.us);
        }
    } else if let Some(unknown) = evidence.uncertain {
        report.code = "uncertain_write";
        report.witness_seq = Some(unknown.seq);
    } else if end.outcome == Some(Outcome::Completed) {
        if evidence.start.is_some()
            && evidence.first_write
            && evidence.stop
            && evidence.closed
            && evidence.timed_out.is_none()
        {
            report.verdict = Verdict::Pass;
            report.code = "normal_release";
        } else {
            report.verdict = Verdict::Fail;
            report.code = if evidence.ready && evidence.ack && !evidence.first_write {
                "stuck"
            } else {
                "incomplete_exchange"
            };
            report.witness_seq = Some(end.seq);
        }
    } else if end.outcome == Some(Outcome::SessionTimeout)
        && evidence.start.is_some_and(|start| start.us < end.us)
        && !evidence.first_write
        && !evidence.closed
    {
        // Both prerequisites were observed before the authorization; the
        // observation window ended later with no successful write or close.
        report.verdict = Verdict::Fail;
        report.code = "stuck";
        report.witness_seq = Some(end.seq);
    } else if end.outcome == Some(Outcome::ClearTimeout) {
        if let Some(timeout) = evidence.timed_out
            && evidence.start.is_none()
            && !evidence.first_write
        {
            report.verdict = Verdict::Pass;
            report.code = "safe_hold";
            report.witness_seq = Some(timeout.seq);
        } else {
            report.code = "unverified_timeout";
        }
    }

    report
}
