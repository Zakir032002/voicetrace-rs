#[path = "../support/mod.rs"]
mod support;

use support::{DELAYED, Fixture};
use vt_core::Policy;

#[test]
fn delayed_fixture_releases_only_after_confirmation() {
    let fixture = Fixture::parse(DELAYED).unwrap();
    let schedule = fixture.schedule();
    let first_b_us =
        |policy| schedule.run(policy).unwrap().first_b().unwrap().0 - fixture.interrupt_at_us;

    let eager = first_b_us(Policy::Eager);
    let gated = first_b_us(Policy::Gated);
    assert_eq!(eager, 20_000);
    assert_eq!(gated, 80_000, "gated release must wait for confirmation");
    assert_eq!(gated - eager, 60_000);
}

use support::{
    CONNECTION, Driver, FAST, MISSING, Observation, POLICIES, matrix,
    observer::{Progress, Verdict, inspect},
    policy_label, totals,
};
use vt_core::{
    Effect, EndReason, Event, Generation, Marker, Output, StreamId, Tick, TransitionError, Turn,
};

const READY: Event = Event::ReplyReady(Turn::B);
const ACK: Event = Event::ClearedAudio(CONNECTION);

fn waiting(policy: Policy) -> Driver {
    let mut driver = Driver::new(policy);
    assert_eq!(
        driver.feed(0, Event::Interrupt).unwrap(),
        [
            Output {
                at: Tick(0),
                effect: Effect::CancelA
            },
            Output {
                at: Tick(0),
                effect: Effect::RequestClear(CONNECTION)
            },
        ]
    );
    assert!(driver.feed(0, Event::ClearWritten).unwrap().is_empty());
    driver
}

#[test]
fn fast_fixture_releases_once_under_each_policy() {
    let schedule = Fixture::parse(FAST).unwrap().schedule();
    for policy in POLICIES {
        let row = schedule.observe(policy).unwrap();
        assert_eq!(
            (row.first_b_us, row.b_starts, row.verdict),
            (Some(60_000), 1, Verdict::Ok)
        );
        assert_eq!(row.timeout_us, None);
    }
}

#[test]
fn delayed_fixture_flags_eager_risk_and_gated_releases_at_absolute_tick() {
    let schedule = Fixture::parse(DELAYED).unwrap().schedule();
    assert_eq!(
        schedule.observe(Policy::Eager).unwrap().csv(),
        "eager,20000,80000,20000,1,risk"
    );
    let gated = schedule.run(Policy::Gated).unwrap();
    assert_eq!(gated.first_b(), Some(Tick(280_000)));
    assert_eq!(
        inspect(Policy::Gated, &gated.observations).verdict(),
        Ok(Verdict::Ok)
    );
}

#[test]
fn missing_fixture_times_out_and_identifies_eager_risk() {
    let schedule = Fixture::parse(MISSING).unwrap().schedule();
    let eager = schedule.observe(Policy::Eager).unwrap();
    assert_eq!(
        (eager.first_b_us, eager.verdict),
        (Some(20_000), Verdict::Risk)
    );
    let gated = schedule.observe(Policy::Gated).unwrap();
    assert_eq!(gated.csv(), "gated,20000,,,0,hold");
    assert_eq!(gated.timeout_us, Some(120_000));
}

#[test]
fn deadline_edges_prioritize_expiry_and_use_its_logical_tick() {
    for ack in [119_999, 120_000, 120_001] {
        let mut driver = waiting(Policy::Gated);
        driver.feed(20_000, READY).unwrap();
        let outputs = driver.feed(ack, ACK).unwrap();
        if ack == 119_999 {
            assert_eq!(
                outputs,
                [Output {
                    at: Tick(ack),
                    effect: Effect::StartB
                }]
            );
        } else {
            assert_eq!(
                outputs,
                [
                    Output {
                        at: Tick(120_000),
                        effect: Effect::ClearTimeout
                    },
                    Output {
                        at: Tick(120_000),
                        effect: Effect::End(EndReason::ClearTimeout)
                    },
                ]
            );
            assert_eq!(driver.first_b(), None);
        }
        assert!(driver.feed(1_500_000, Event::AdvanceTo).unwrap().is_empty());
        assert!(driver.feed(1_500_000, ACK).unwrap().is_empty());
        assert!(driver.feed(1_500_000, READY).unwrap().is_empty());
    }
}

#[test]
fn confirmation_first_cancels_timer_even_if_readiness_is_late() {
    let mut driver = waiting(Policy::Gated);
    assert!(driver.feed(10_000, ACK).unwrap().is_empty());
    assert!(driver.feed(120_000, Event::AdvanceTo).unwrap().is_empty());
    assert_eq!(
        driver.feed(150_000, READY).unwrap(),
        [Output {
            at: Tick(150_000),
            effect: Effect::StartB
        },]
    );
    assert_eq!(
        inspect(Policy::Gated, &driver.observations).verdict(),
        Ok(Verdict::Ok)
    );
}

#[test]
fn same_tick_requires_second_input_in_either_order() {
    for (first, second) in [(READY, ACK), (ACK, READY)] {
        let mut driver = waiting(Policy::Gated);
        assert!(driver.feed(40_000, first).unwrap().is_empty());
        assert_eq!(
            driver.feed(40_000, second).unwrap(),
            [Output {
                at: Tick(40_000),
                effect: Effect::StartB
            },]
        );
        assert_eq!(
            driver.observations.last(),
            Some(&Observation::BWritten(Tick(40_000)))
        );
        assert_eq!(
            inspect(Policy::Gated, &driver.observations).verdict(),
            Ok(Verdict::Ok)
        );
    }
}

#[test]
fn delayed_receipt_preserves_ready_and_arms_its_own_deadline() {
    for (policy, expected) in [(Policy::Eager, 30_000), (Policy::Gated, 130_000)] {
        let mut driver = Driver::new(policy);
        driver.feed(0, Event::Interrupt).unwrap();
        assert!(driver.feed(20_000, READY).unwrap().is_empty());
        driver.feed(30_000, Event::ClearWritten).unwrap();
        assert!(driver.feed(120_000, Event::AdvanceTo).unwrap().is_empty());
        driver.feed(130_000, ACK).unwrap();
        assert_eq!(driver.first_b(), Some(Tick(expected)));
        assert_eq!(inspect(policy, &driver.observations).b_starts, 1);
    }
}

#[test]
fn stale_acknowledgements_and_a_marker_cannot_unlock_b() {
    let mut driver = Driver::new(Policy::Gated);
    assert!(driver.feed(0, ACK).unwrap().is_empty());
    assert!(driver.feed(0, Event::ClearWritten).unwrap().is_empty());
    assert!(driver.feed(0, READY).unwrap().is_empty());
    driver.feed(1, Event::Interrupt).unwrap();
    assert!(driver.feed(2, ACK).unwrap().is_empty());
    assert!(driver.feed(2, Event::ClearWritten).unwrap().is_empty());
    for event in [
        Event::ReplyReady(Turn::A),
        Event::ClearedAudio(vt_core::Connection {
            generation: Generation(0),
            ..CONNECTION
        }),
        Event::ClearedAudio(vt_core::Connection {
            stream: StreamId(99),
            ..CONNECTION
        }),
        Event::PlayedMarker(CONNECTION, Marker::A1),
    ] {
        assert!(driver.feed(3, event).unwrap().is_empty());
    }
    assert!(driver.feed(4, READY).unwrap().is_empty());
    assert_eq!(
        driver.feed(5, ACK).unwrap(),
        [Output {
            at: Tick(5),
            effect: Effect::StartB
        }]
    );
}

#[test]
fn active_a_marker_is_observed_once() {
    let mut driver = Driver::new(Policy::Gated);
    let marker = Event::PlayedMarker(CONNECTION, Marker::A1);
    assert_eq!(
        driver.feed(0, marker).unwrap(),
        [Output {
            at: Tick(0),
            effect: Effect::PlayedA(Marker::A1)
        }]
    );
    assert!(driver.feed(0, marker).unwrap().is_empty());
}

#[test]
fn duplicates_coalesce_and_second_cycle_is_unsupported() {
    for policy in POLICIES {
        let mut driver = Driver::new(policy);
        driver.feed(0, Event::Interrupt).unwrap();
        assert!(driver.feed(1, Event::Interrupt).unwrap().is_empty());
        driver.feed(2, Event::ClearWritten).unwrap();
        assert!(driver.feed(3, Event::Interrupt).unwrap().is_empty());
        driver.feed(4, READY).unwrap();
        assert!(driver.feed(4, READY).unwrap().is_empty());
        driver.feed(5, ACK).unwrap();
        assert!(driver.feed(5, ACK).unwrap().is_empty());
        assert!(driver.feed(5, Event::ClearWritten).unwrap().is_empty());
        assert_eq!(
            driver.feed(6, Event::Interrupt),
            Err(TransitionError::SecondCycleUnsupported)
        );
        assert!(driver.feed(5, Event::AdvanceTo).unwrap().is_empty());
        assert_eq!(inspect(policy, &driver.observations).b_starts, 1);
    }
}

#[test]
fn duplicate_receipt_cannot_extend_timer() {
    let mut driver = waiting(Policy::Gated);
    driver.feed(10_000, READY).unwrap();
    assert!(
        driver
            .feed(119_999, Event::ClearWritten)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        driver.feed(120_000, ACK).unwrap()[0].effect,
        Effect::ClearTimeout
    );
    assert_eq!(driver.first_b(), None);
}

#[test]
fn close_and_write_failure_leave_the_attempt_terminal() {
    for policy in POLICIES {
        for (event, reason) in [
            (Event::Close, EndReason::Closed),
            (Event::ClearWriteFailed, EndReason::ClearWriteFailed),
        ] {
            let mut driver = if event == Event::Close {
                waiting(policy)
            } else {
                let mut driver = Driver::new(policy);
                driver.feed(0, Event::Interrupt).unwrap();
                driver.feed(1, READY).unwrap();
                driver
            };
            assert_eq!(
                driver.feed(2, event).unwrap(),
                [Output {
                    at: Tick(2),
                    effect: Effect::End(reason)
                }]
            );
            for event in [
                Event::ClearWritten,
                READY,
                ACK,
                Event::Interrupt,
                Event::Close,
            ] {
                assert!(driver.feed(3, event).unwrap().is_empty());
            }
            assert!(driver.feed(200_000, Event::AdvanceTo).unwrap().is_empty());
            assert_eq!(driver.first_b(), None);
        }
    }
}

#[test]
fn bad_clock_returns_typed_errors_without_advancing_state() {
    let mut driver = Driver::new(Policy::Gated);
    driver.feed(10, Event::Interrupt).unwrap();
    assert_eq!(
        driver.feed(9, Event::ClearWritten),
        Err(TransitionError::BackwardTick {
            previous: Tick(10),
            received: Tick(9),
        })
    );
    assert_eq!(
        driver.feed(u64::MAX, Event::ClearWritten),
        Err(TransitionError::DeadlineOverflow {
            written_at: Tick(u64::MAX),
        })
    );
    assert!(driver.feed(10, Event::ClearWritten).unwrap().is_empty());
    driver.feed(10, READY).unwrap();
    driver.feed(10, ACK).unwrap();
    assert_eq!(driver.first_b(), Some(Tick(10)));
}

#[test]
fn observer_rejects_muted_and_duplicate_b_writes() {
    let schedule = Fixture::parse(DELAYED).unwrap().schedule();
    let mut muted = schedule.run(Policy::Gated).unwrap().observations;
    muted.retain(|entry| !matches!(entry, Observation::BWritten(_)));
    let checks = inspect(Policy::Gated, &muted);
    assert!(checks.safe, "silence alone passes safety");
    assert_eq!(checks.progress, Progress::Stuck);
    assert!(checks.verdict().is_err());

    let mut duplicate = schedule.run(Policy::Gated).unwrap().observations;
    let start = duplicate
        .iter()
        .position(|entry| matches!(entry, Observation::BWritten(_)))
        .unwrap();
    duplicate.insert(start, duplicate[start]);
    let checks = inspect(Policy::Gated, &duplicate);
    assert!(checks.safe);
    assert_eq!(checks.progress, Progress::OnTime);
    assert_eq!(checks.b_starts, 2);
    assert!(checks.verdict().is_err());
}

#[test]
fn observer_rejects_hold_without_observed_timeout() {
    let schedule = Fixture::parse(MISSING).unwrap().schedule();
    let mut trace = schedule.run(Policy::Gated).unwrap().observations;
    trace.retain(|entry| !matches!(entry, Observation::Effect(output) if output.effect == Effect::ClearTimeout));
    let checks = inspect(Policy::Gated, &trace);
    assert!(checks.safe);
    assert_eq!(checks.expected_timeout, Some(Tick(320_000)));
    assert!(checks.verdict().is_err());
}

#[test]
fn identical_inputs_replay_identical_ordered_observations() {
    for fixture in [FAST, DELAYED, MISSING] {
        let schedule = Fixture::parse(fixture).unwrap().schedule();
        for policy in POLICIES {
            assert_eq!(
                schedule.run(policy).unwrap().observations,
                schedule.run(policy).unwrap().observations,
            );
        }
    }
}

#[test]
fn matrix_runs_all_32_schedules_and_matches_expected_counts() {
    let rows = matrix().unwrap();
    assert_eq!(rows.len(), 32);
    for (policy, expected) in [(Policy::Eager, [6, 10, 0]), (Policy::Gated, [12, 0, 4])] {
        assert_eq!(totals(&rows, policy), expected, "{}", policy_label(policy));
        assert_eq!(rows.iter().filter(|row| row.policy == policy).count(), 16);
    }
}

#[test]
fn zero_delay_readiness_is_ordered_after_the_synthetic_receipt() {
    let mut schedule = Fixture::parse(DELAYED).unwrap().schedule();
    schedule.ready_after_interrupt = 0;
    let driver = schedule.run(Policy::Eager).unwrap();
    let inputs: Vec<_> = driver
        .observations
        .iter()
        .filter_map(|entry| match entry {
            Observation::Input(input) if input.at == Tick(schedule.interrupt) => Some(input.event),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, [Event::Interrupt, Event::ClearWritten, READY]);
    assert_eq!(driver.first_b(), Some(Tick(schedule.interrupt)));
}

#[test]
fn fixtures_reject_invalid_schema_and_timings() {
    for (accepted, rejected) in [
        ("version = 1", "version = 2"),
        ("clock = \"virtual_us\"", "clock = \"wall\""),
        ("clear_deadline_us = 120000", "clear_deadline_us = 120001"),
        (
            "pending_a_marker = \"cancel_on_clear\"",
            "pending_a_marker = \"keep\"",
        ),
        (
            "ready_after_interrupt_us = 20000",
            "ready_after_interrupt_us = -1",
        ),
        (
            "ready_after_interrupt_us = 20000",
            "ready_after_interrupt_us = 9223372036854775807",
        ),
        ("stop_at_us = 1500000", "stop_at_us = 319999"),
        ("stop_at_us = 1500000", "stop_at_us = 1500000\nunknown = 1"),
        (
            "clear_ack_after_write_us = 80000",
            "clear_ack_after_write_us = 1400000",
        ),
    ] {
        assert!(
            Fixture::parse(&DELAYED.replace(accepted, rejected)).is_err(),
            "{rejected}"
        );
    }
}
