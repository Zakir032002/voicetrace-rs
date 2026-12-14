//! Opt-in local compute benchmark. CI runs the small invariant test below.

use std::{env, hint::black_box, num::NonZeroU64, time::Instant};

use serde::Serialize;
use vt_audit::Verdict;
use vt_core::{
    Connection, Effect, EndReason, Engine, Event, Generation, Input, Marker, Output, Policy,
    StreamId, Tick, Turn,
};
use vt_trace::{Event as Record, Outcome, Recorder, Source, Trace};

const SESSIONS: usize = 8_192;
const INPUTS: usize = 6;
const TRIALS: usize = 5;
const WARMUPS: usize = 2;
const RECORDS: usize = 15;
const CONNECTION: Connection = Connection {
    generation: Generation(1),
    stream: StreamId(1),
};
type Plan = [Input; INPUTS];

fn plans(seed: u64, count: usize) -> Vec<Plan> {
    let mut state = seed;
    (0..count)
        .map(|index| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let jitter = (state >> 32) % 5_000;
            let receipt = 200_000 + jitter;
            let ready = receipt + if index % 2 == 0 { 20_000 } else { 80_000 };
            let ack = receipt + if index % 2 == 0 { 80_000 } else { 20_000 };
            let input = |us, event| Input {
                at: Tick(us),
                event,
            };
            let mut pair = [
                input(ready, Event::ReplyReady(Turn::B)),
                input(ack, Event::ClearedAudio(CONNECTION)),
            ];
            pair.sort_unstable_by_key(|input| input.at);
            [
                input(1, Event::PlayedMarker(CONNECTION, Marker::A1)),
                input(200_000, Event::Interrupt),
                input(receipt, Event::ClearWritten),
                pair[0],
                pair[1],
                input(ready.max(ack) + 400_000, Event::Close),
            ]
        })
        .collect()
}

fn record(recorder: &mut Recorder, input: Input, outputs: &[Output]) {
    let input_record = match input.event {
        Event::Interrupt => Some(Record::Interrupt),
        Event::ClearWritten => Some(Record::ClearWritten),
        Event::ReplyReady(Turn::B) => Some(Record::ReadyB),
        Event::ClearedAudio(_) => Some(Record::ClearAckRx),
        Event::Close => {
            // The paired synthetic peer completed playback before closing.
            recorder.observe(input.at.0, Record::B1Played);
            recorder.observe(input.at.0, Record::StopWritten);
            Some(Record::PeerClosed)
        }
        _ => None,
    };
    if let Some(event) = input_record {
        recorder.observe(input.at.0, event);
    }
    for output in outputs {
        match output.effect {
            Effect::PlayedA(_) => recorder.observe(output.at.0, Record::A1Played),
            Effect::RequestClear(_) => recorder.observe(output.at.0, Record::ClearRequested),
            Effect::StartB => {
                recorder.observe(output.at.0, Record::StartB);
                recorder.observe(output.at.0, Record::FirstBWritten);
                recorder.observe(output.at.0, Record::B1Written);
            }
            _ => {}
        }
    }
}

#[derive(Debug, Default, Eq, PartialEq, Serialize)]
struct Counts {
    events: usize,
    effects: usize,
    releases: usize,
    closes: usize,
    records: usize,
    dropped: u64,
}

fn execute<const CAPTURE: bool, const TIMED: bool>(
    plans: &[Plan],
    samples: &mut Vec<u64>,
    mut on_effect: impl FnMut(Output),
    mut on_trace: impl FnMut(Trace),
) -> Counts {
    let mut counts = Counts::default();
    for plan in plans {
        let mut engine = Engine::new(Policy::Gated, CONNECTION, Tick(0));
        let mut recorder = CAPTURE.then(|| {
            let mut recorder = Recorder::new(Source::Synthetic, NonZeroU64::MIN, 32);
            recorder.observe(0, Record::SessionStarted);
            recorder.observe(0, Record::A1Written);
            recorder
        });
        for &input in black_box(plan) {
            let timer = TIMED.then(Instant::now);
            let outputs = engine.step(black_box(input)).unwrap();
            if let Some(recorder) = &mut recorder {
                record(recorder, input, &outputs);
            }
            black_box(&outputs);
            if let Some(timer) = timer {
                samples.push(ns(timer));
            }
            counts.events += 1;
            counts.effects += outputs.len();
            for output in outputs {
                counts.releases += usize::from(output.effect == Effect::StartB);
                counts.closes += usize::from(output.effect == Effect::End(EndReason::Closed));
                on_effect(output);
            }
        }
        if let Some(recorder) = recorder {
            let trace = recorder.finish(plan[INPUTS - 1].at.0, Outcome::Completed);
            counts.records += trace.rows().len();
            counts.dropped += trace.dropped();
            black_box(&trace);
            on_trace(trace);
        }
    }
    assert_counts(&counts, plans.len(), CAPTURE);
    counts
}

fn assert_counts(counts: &Counts, sessions: usize, capture: bool) {
    assert_eq!(counts.events, sessions * INPUTS);
    assert_eq!(counts.effects, sessions * 5);
    assert_eq!(counts.releases, sessions);
    assert_eq!(counts.closes, sessions);
    assert_eq!(counts.records, if capture { sessions * RECORDS } else { 0 });
    assert_eq!(counts.dropped, 0);
}

fn verify(plans: &[Plan]) -> Vec<Trace> {
    let mut core = Vec::new();
    let mut traced = Vec::new();
    let mut traces = Vec::with_capacity(plans.len());
    execute::<false, false>(plans, &mut Vec::new(), |output| core.push(output), drop);
    execute::<true, false>(
        plans,
        &mut Vec::new(),
        |output| traced.push(output),
        |trace| traces.push(trace),
    );
    assert_eq!(core, traced, "trace recording changed engine decisions");
    traces
}

fn encode(trace: &Trace) -> Vec<u8> {
    let mut bytes = Vec::new();
    trace.write(&mut bytes).unwrap();
    bytes
}

fn verify_encoded(encoded: &[Vec<u8>]) {
    for bytes in encoded {
        let report = black_box(vt_audit::check(bytes.as_slice()));
        assert_eq!(
            (report.verdict, report.code),
            (Verdict::Pass, "normal_release")
        );
    }
}

fn ns(timer: Instant) -> u64 {
    timer
        .elapsed()
        .as_nanos()
        .try_into()
        .expect("benchmark duration fits u64")
}

#[derive(Serialize)]
struct Percentiles {
    p50: u64,
    p95: u64,
    p99: u64,
}

fn percentiles(samples: &mut [u64]) -> Percentiles {
    samples.sort_unstable();
    let get = |pct: usize| samples[(samples.len() * pct).div_ceil(100) - 1];
    Percentiles {
        p50: get(50),
        p95: get(95),
        p99: get(99),
    }
}

#[derive(Serialize)]
struct Mode {
    batch_ns: u64,
    batch_ns_per_event: f64,
    events_per_second: f64,
    event_ns: Percentiles,
    counts: Counts,
}

fn measure_mode<const CAPTURE: bool>(plans: &[Plan]) -> Mode {
    let before = Instant::now();
    let counts = black_box(execute::<CAPTURE, false>(
        plans,
        &mut Vec::new(),
        |_| {},
        drop,
    ));
    let batch_ns = ns(before);
    let mut samples = Vec::with_capacity(counts.events);
    let observed = execute::<CAPTURE, true>(plans, &mut samples, |_| {}, drop);
    assert_eq!(counts, observed);
    Mode {
        batch_ns,
        batch_ns_per_event: batch_ns as f64 / counts.events as f64,
        events_per_second: counts.events as f64 * 1e9 / batch_ns as f64,
        event_ns: percentiles(&mut samples),
        counts,
    }
}

#[derive(Serialize)]
struct Offline {
    total_ns: u64,
    ns_per_trace: f64,
    traces_per_second: f64,
}

fn offline(total_ns: u64, traces: usize) -> Offline {
    Offline {
        total_ns,
        ns_per_trace: total_ns as f64 / traces as f64,
        traces_per_second: traces as f64 * 1e9 / total_ns as f64,
    }
}

#[derive(Serialize)]
struct Trial {
    order: [&'static str; 2],
    core: Mode,
    traced: Mode,
    added_batch_ns_per_event: f64,
    added_batch_percent: f64,
    timer_ns: Percentiles,
    serialization: Offline,
    audit: Offline,
}

fn trial(plans: &[Plan], traces: &[Trace], encoded: &[Vec<u8>], traced_first: bool) -> Trial {
    let (core, traced, order) = if traced_first {
        let traced = measure_mode::<true>(plans);
        (measure_mode::<false>(plans), traced, ["traced", "core"])
    } else {
        let core = measure_mode::<false>(plans);
        (core, measure_mode::<true>(plans), ["core", "traced"])
    };
    let mut timer = Vec::with_capacity(core.counts.events);
    for _ in 0..core.counts.events {
        let start = Instant::now();
        black_box(());
        timer.push(ns(start));
    }
    let before = Instant::now();
    for trace in traces {
        black_box(encode(black_box(trace)));
    }
    let serialization = offline(ns(before), traces.len());
    let before = Instant::now();
    verify_encoded(black_box(encoded));
    let audit = offline(ns(before), encoded.len());
    let added_batch_ns_per_event = traced.batch_ns_per_event - core.batch_ns_per_event;
    Trial {
        order,
        added_batch_ns_per_event,
        added_batch_percent: added_batch_ns_per_event * 100.0 / core.batch_ns_per_event,
        core,
        traced,
        timer_ns: percentiles(&mut timer),
        serialization,
        audit,
    }
}

fn warm<const CAPTURE: bool>(plans: &[Plan], passes: usize) {
    for _ in 0..passes {
        black_box(execute::<CAPTURE, false>(
            plans,
            &mut Vec::new(),
            |_| {},
            drop,
        ));
    }
}

fn measure(seed: u64) {
    let plans = plans(seed, SESSIONS);
    let traces = verify(&plans);
    let encoded: Vec<_> = traces.iter().map(encode).collect();
    verify_encoded(&encoded);
    warm::<false>(&plans, WARMUPS);
    warm::<true>(&plans, WARMUPS);
    let trials: Vec<_> = (0..TRIALS)
        .map(|i| trial(&plans, &traces, &encoded, i % 2 != 0))
        .collect();
    let report = serde_json::json!({
        "seed": seed, "sessions_per_mode": plans.len(), "events_per_mode": plans.len() * INPUTS,
        "warmup_passes_per_mode": WARMUPS, "serialized_bytes_per_trial": encoded.iter().map(Vec::len).sum::<usize>(),
        "decisions_identical": true, "trials": trials,
    });
    println!("{report}");
}

fn rss<const CAPTURE: bool>(seed: u64) {
    let plans = plans(seed, SESSIONS);
    warm::<CAPTURE>(&plans, WARMUPS + TRIALS);
    let status =
        std::fs::read_to_string("/proc/self/status").expect("peak RSS requires Linux procfs");
    let peak_kib: u64 = status
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmHWM:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .expect("kernel peak RSS in KiB");
    println!(
        "{}",
        serde_json::json!({
            "mode": if CAPTURE { "traced" } else { "core" }, "peak_rss_kib": peak_kib,
            "events_per_pass": plans.len() * INPUTS, "passes": WARMUPS + TRIALS, "seed": seed,
        })
    );
}

fn main() {
    if cfg!(debug_assertions) {
        eprintln!("run the benchmark with --release");
        std::process::exit(2);
    }
    let args: Vec<_> = env::args().skip(1).collect();
    let (mode, seed) = match args.as_slice() {
        [mode, seed] => (mode.as_str(), seed.parse().expect("integer seed")),
        _ => panic!("expected MODE SEED (measure, rss-core, rss-traced)"),
    };
    match mode {
        "measure" => measure(seed),
        "rss-core" => rss::<false>(seed),
        "rss-traced" => rss::<true>(seed),
        _ => panic!("unknown benchmark mode"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_sanity_compares_active_engines_and_audits_every_trace() {
        let plans = plans(42, 8);
        let traces = verify(&plans);
        let encoded: Vec<_> = traces.iter().map(encode).collect();
        verify_encoded(&encoded);
        for first in [false, true] {
            let measured = trial(&plans, &traces, &encoded, first);
            assert_eq!(measured.core.counts.events, 48);
            assert_eq!(measured.traced.counts.records, 120);
            assert_eq!(measured.traced.counts.dropped, 0);
            assert_eq!(measured.order[0], if first { "traced" } else { "core" });
        }
    }
}
