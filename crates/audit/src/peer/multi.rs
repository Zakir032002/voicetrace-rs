use super::*;

#[derive(Default, Debug, Serialize)]
pub struct CycleWitness {
    pub clear_rx: Option<Point>,
    pub first_rx: Option<Point>,
    pub ack_begin: Option<Point>,
    pub ack_done: Option<Point>,
}

#[derive(Serialize)]
pub struct Cycle {
    pub cycle: u8,
    /// Primary finding for the cycle, including any retired audio.
    pub code: &'static str,
    /// Timing of the expected replacement, independent of other frames.
    pub replacement_ordering: &'static str,
    pub early_by_us: Option<u64>,
    pub witness: CycleWitness,
}

#[derive(Serialize)]
pub struct MultiReport {
    pub source: &'static str,
    pub verdict: Verdict,
    pub code: &'static str,
    pub dropped: u64,
    pub cycles: Vec<Cycle>,
    pub retired_b_rx: Option<Point>,
    pub protocol: Finding,
    pub ordering: Finding,
    pub termination: End,
}

#[derive(Default)]
struct Windows {
    current: Option<usize>,
    witnesses: [CycleWitness; 2],
    retired_b_rx: Option<Point>,
    ambiguous_clear: bool,
    invalid_ack: bool,
    ack_failed: bool,
    unexpected_clear: bool,
    misplaced_audio: bool,
}

impl Windows {
    fn observe(&mut self, row: &vt_trace::peer::Observation) {
        match row.event {
            Event::ClearRx => {
                let index = match self.current {
                    None => 0,
                    Some(index) if self.witnesses[index].ack_done.is_none() => {
                        self.ambiguous_clear = true;
                        return;
                    }
                    Some(0) => 1,
                    Some(_) => {
                        self.unexpected_clear = true;
                        return;
                    }
                };
                self.current = Some(index);
                self.witnesses[index].clear_rx = Some(row.at);
            }
            Event::AdditionalClearRx => self.ambiguous_clear = true,
            Event::AckBegin | Event::AckDone | Event::AckFailed => {
                let Some(index) = self.current else {
                    self.invalid_ack = true;
                    return;
                };
                let witness = &mut self.witnesses[index];
                if self.ack_failed {
                    self.invalid_ack = true;
                    return;
                }
                match row.event {
                    Event::AckBegin if witness.ack_begin.is_none() => {
                        witness.ack_begin = Some(row.at);
                    }
                    Event::AckDone if witness.ack_begin.is_some() && witness.ack_done.is_none() => {
                        witness.ack_done = Some(row.at);
                    }
                    Event::AckFailed
                        if witness.ack_begin.is_some() && witness.ack_done.is_none() =>
                    {
                        self.ack_failed = true;
                    }
                    _ => self.invalid_ack = true,
                }
            }
            Event::AudioRx { turn, .. } => match (self.current, turn) {
                (Some(index @ 0), Turn::B) | (Some(index @ 1), Turn::C) => {
                    self.witnesses[index].first_rx.get_or_insert(row.at);
                }
                (Some(1), Turn::B) => {
                    self.retired_b_rx.get_or_insert(row.at);
                }
                (Some(_), Turn::A) | (None, Turn::B | Turn::C) | (Some(0), Turn::C) => {
                    self.misplaced_audio = true;
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn inconclusive(code: &'static str) -> Finding {
    Finding::of(Verdict::Inconclusive, code)
}

fn evaluate_cycle(witness: &CycleWitness, omitted: bool) -> (Finding, Option<u64>) {
    let Some(first) = witness.first_rx else {
        return (inconclusive("no_replacement_observed"), None);
    };
    match (witness.ack_begin, witness.ack_done) {
        (None, None) if omitted => (Finding::of(Verdict::Fail, "observed_without_ack"), None),
        (Some(_), _) if omitted => (inconclusive("unexpected_ack"), None),
        (Some(begin), _) if first.seq < begin.seq => (
            Finding::of(Verdict::Fail, "observed_before_ack"),
            begin.us.checked_sub(first.us),
        ),
        (Some(_), Some(done)) if done.seq < first.seq => {
            (Finding::of(Verdict::Pass, "observed_after_ack"), None)
        }
        (Some(_), _) => (inconclusive("ack_send_overlap"), None),
        _ => (inconclusive("incomplete_ack_evidence"), None),
    }
}

/// Reconstruct cycle boundaries from observed clears and completed writes.
/// The omission schedule is experiment configuration, never a substitute for
/// an observed acknowledgement.
pub fn evaluate_two(evidence: &Evidence, omitted: [bool; 2]) -> MultiReport {
    let facts = scan(evidence, true);
    let protocol = protocol(evidence, &facts);
    let mut windows = Windows::default();
    for row in evidence.rows() {
        windows.observe(row);
    }
    let mut cycles = Vec::with_capacity(2);
    let mut first_failure = None;
    let mut first_inconclusive = None;
    let intact = ledger_intact(evidence);
    for (index, (witness, omitted)) in windows.witnesses.into_iter().zip(omitted).enumerate() {
        if witness.clear_rx.is_none() {
            break;
        }
        let (finding, early_by_us) = if intact {
            evaluate_cycle(&witness, omitted)
        } else {
            (inconclusive("truncated_evidence"), None)
        };
        match finding.verdict {
            Verdict::Fail => {
                first_failure.get_or_insert(finding);
            }
            Verdict::Inconclusive => {
                first_inconclusive.get_or_insert(finding);
            }
            Verdict::Pass => {}
        }
        cycles.push(Cycle {
            cycle: index as u8 + 1,
            code: if intact && index == 1 && windows.retired_b_rx.is_some() {
                "retired_turn_audio"
            } else {
                finding.code
            },
            replacement_ordering: finding.code,
            early_by_us,
            witness,
        });
    }

    let ordering = if facts.first_problem.is_some() {
        inconclusive("protocol_error")
    } else if !intact {
        inconclusive("truncated_evidence")
    } else if windows.ambiguous_clear {
        inconclusive("ambiguous_clear")
    } else if windows.invalid_ack {
        inconclusive("ambiguous_ack")
    } else if windows.retired_b_rx.is_some() {
        Finding::of(Verdict::Fail, "retired_turn_audio")
    } else if let Some(finding) = first_failure {
        finding
    } else if facts.ack_failed {
        inconclusive("ack_write_failed")
    } else if evidence.end != End::WindowComplete {
        inconclusive("truncated_evidence")
    } else if !facts.trigger {
        inconclusive("missing_trigger")
    } else if facts.invalid_playout {
        inconclusive("invalid_playout_evidence")
    } else if !evidence.fixture || facts.counts.unknown != 0 {
        inconclusive("unknown_turn")
    } else if windows.misplaced_audio {
        inconclusive("audio_outside_cycle")
    } else if windows.unexpected_clear {
        inconclusive("unexpected_clear")
    } else if cycles.len() < 2 {
        inconclusive("missing_cycle")
    } else {
        first_inconclusive.unwrap_or(Finding::of(Verdict::Pass, "all_cycles_pass"))
    };
    let finding = if protocol.verdict == Verdict::Fail {
        protocol
    } else {
        ordering
    };
    MultiReport {
        source: "external_loopback",
        verdict: finding.verdict,
        code: finding.code,
        dropped: evidence.dropped(),
        cycles,
        retired_b_rx: windows.retired_b_rx,
        protocol,
        ordering,
        termination: evidence.end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(turn: Turn) -> Event {
        Event::AudioRx { turn, bytes: 160 }
    }

    #[test]
    fn first_cycle_passes_and_second_has_its_own_early_witness() {
        let mut evidence = Evidence::new(true);
        evidence.end = End::WindowComplete;
        for (us, event) in [
            (0, Event::MediaTrigger),
            (10_000, Event::ClearRx),
            (90_000, Event::AckBegin),
            (90_100, Event::AckDone),
            (100_000, audio(Turn::B)),
            (200_000, Event::ClearRx),
            (220_000, audio(Turn::C)),
            (280_000, Event::AckBegin),
            (280_090, Event::AckDone),
        ] {
            evidence.observe(us, event);
        }
        let report = evaluate_two(&evidence, [false, false]);
        assert_eq!(
            report.cycles.len(),
            2,
            "each physical clear needs its own witness"
        );
        assert_eq!(report.verdict, Verdict::Fail);
        assert_eq!(report.code, "observed_before_ack");
        let [first, second] = report.cycles.as_slice() else {
            unreachable!()
        };
        assert_eq!(first.code, "observed_after_ack");
        assert_eq!(first.early_by_us, None);
        assert_eq!(first.witness.ack_done, Some(Point { seq: 4, us: 90_100 }));
        assert_eq!(second.code, "observed_before_ack");
        assert_eq!(second.early_by_us, Some(60_000));
        assert_eq!(
            second.witness.clear_rx,
            Some(Point {
                seq: 6,
                us: 200_000
            })
        );
        assert_eq!(
            second.witness.first_rx,
            Some(Point {
                seq: 7,
                us: 220_000
            })
        );
        assert_eq!(
            second.witness.ack_begin,
            Some(Point {
                seq: 8,
                us: 280_000
            })
        );
        assert_eq!(
            second.witness.ack_done,
            Some(Point {
                seq: 9,
                us: 280_090
            })
        );
    }

    fn second_at_tied_tick(events: &[Event]) -> Evidence {
        let mut evidence = Evidence::new(true);
        evidence.end = End::WindowComplete;
        for event in [
            Event::MediaTrigger,
            Event::ClearRx,
            Event::AckBegin,
            Event::AckDone,
            audio(Turn::B),
            Event::ClearRx,
        ]
        .into_iter()
        .chain(events.iter().copied())
        {
            evidence.observe(0, event);
        }
        evidence
    }

    #[test]
    fn stale_b_fails_cycle_two_even_when_c_follows_the_ack() {
        let evidence = second_at_tied_tick(&[
            Event::AckBegin,
            Event::AckDone,
            audio(Turn::B),
            audio(Turn::C),
        ]);
        let report = evaluate_two(&evidence, [false, false]);
        assert_eq!(report.verdict, Verdict::Fail);
        assert_eq!(report.code, "retired_turn_audio");
        assert_eq!(report.cycles[0].code, "observed_after_ack");
        let second = &report.cycles[1];
        assert_eq!(second.code, "retired_turn_audio");
        assert_eq!(second.replacement_ordering, "observed_after_ack");
        assert_eq!(second.early_by_us, None);
        assert_eq!(report.retired_b_rx, Some(Point { seq: 9, us: 0 }));
        assert_eq!(second.witness.first_rx, Some(Point { seq: 10, us: 0 }));
    }

    #[test]
    fn sequence_resolves_equal_ticks_and_ack_send_overlap() {
        let cases = [
            (
                [audio(Turn::C), Event::AckBegin, Event::AckDone],
                Verdict::Fail,
                "observed_before_ack",
                Some(0),
            ),
            (
                [Event::AckBegin, audio(Turn::C), Event::AckDone],
                Verdict::Inconclusive,
                "ack_send_overlap",
                None,
            ),
            (
                [Event::AckBegin, Event::AckDone, audio(Turn::C)],
                Verdict::Pass,
                "all_cycles_pass",
                None,
            ),
        ];
        for (events, verdict, code, gap) in cases {
            let report = evaluate_two(&second_at_tied_tick(&events), [false, false]);
            assert_eq!(report.verdict, verdict);
            assert_eq!(report.code, code);
            assert_eq!(report.cycles[1].early_by_us, gap);
        }
    }

    #[test]
    fn a_second_receipt_cannot_reuse_the_first_ack_or_a_partial_write() {
        for (events, code) in [
            (vec![audio(Turn::C)], "incomplete_ack_evidence"),
            (vec![Event::AckDone, audio(Turn::C)], "ambiguous_ack"),
            (
                vec![
                    Event::AckBegin,
                    Event::AckBegin,
                    Event::AckDone,
                    audio(Turn::C),
                ],
                "ambiguous_ack",
            ),
            (
                vec![Event::AckBegin, audio(Turn::C), Event::AckFailed],
                "ack_write_failed",
            ),
            (
                vec![
                    Event::AckBegin,
                    Event::AckFailed,
                    Event::AckDone,
                    audio(Turn::C),
                ],
                "ambiguous_ack",
            ),
        ] {
            let report = evaluate_two(&second_at_tied_tick(&events), [false, false]);
            assert_eq!(report.verdict, Verdict::Inconclusive);
            assert_eq!(report.code, code);
            if let Some(second) = report.cycles[1].witness.ack_done {
                assert!(second.seq > report.cycles[1].witness.clear_rx.unwrap().seq);
            }
        }
    }

    #[test]
    fn no_pass_with_unknown_dropped_or_incomplete_capture() {
        let ack_then_c = [Event::AckBegin, Event::AckDone, audio(Turn::C)];
        let mut unknown = second_at_tied_tick(&ack_then_c);
        unknown.observe(0, audio(Turn::Unknown));
        let mut protocol_error = second_at_tied_tick(&ack_then_c);
        protocol_error.observe(
            0,
            Event::ProtocolError {
                problem: Problem::WrongStreamId,
            },
        );
        let mut truncated = second_at_tied_tick(&ack_then_c);
        truncated.end = End::Disconnected;
        let mut bounded = second_at_tied_tick(&ack_then_c);
        for _ in 0..vt_trace::peer::MAX_OBSERVATIONS {
            bounded.observe(0, Event::StartSent);
        }
        assert!(bounded.dropped() > 0);
        for (evidence, verdict, code) in [
            (unknown, Verdict::Inconclusive, "unknown_turn"),
            (protocol_error, Verdict::Fail, "wrong_stream_id"),
            (truncated, Verdict::Inconclusive, "truncated_evidence"),
            (bounded, Verdict::Inconclusive, "truncated_evidence"),
        ] {
            let report = evaluate_two(&evidence, [false, false]);
            assert_eq!(report.verdict, verdict);
            assert_eq!(report.code, code);
            assert_eq!(report.dropped, evidence.dropped());
        }
    }
}
