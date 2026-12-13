#[path = "../support/mod.rs"]
mod support;

use std::{env, process::ExitCode};
use support::{DELAYED, FAST, Fixture, MISSING, POLICIES, matrix, policy_label, totals};
use vt_core::Policy;

const CSV_HEADER: &str = "policy,ready_us,ack_us,first_b_us,b_starts,verdict";

fn run() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let csv = match args.next().as_deref() {
        None => false,
        Some("--csv") if args.next().is_none() => true,
        _ => return Err("usage: day1 [--csv]".into()),
    };

    let rows = matrix()?;
    if csv {
        println!("{CSV_HEADER}");
        for row in rows {
            println!("{}", row.csv());
        }
        return Ok(());
    }

    println!("VoiceTrace-RS Day 1 | Synthetic client writes (µs relative to interrupt)");
    for (name, source) in [("fast", FAST), ("delayed", DELAYED), ("missing", MISSING)] {
        let schedule = Fixture::parse(source)?.schedule();
        let eager = schedule.observe(Policy::Eager)?;
        let gated = schedule.observe(Policy::Gated)?;
        let ack = eager
            .ack_us
            .map_or_else(|| "absent".into(), |us| format!("+{us}"));
        let describe =
            |first: Option<u64>| first.map_or_else(|| "held".into(), |us| format!("+{us}"));
        println!(
            "{name}: ready +{}, ack {ack}; eager {} ({}), gated {} ({})",
            eager.ready_us,
            describe(eager.first_b_us),
            eager.verdict.label(),
            describe(gated.first_b_us),
            gated.verdict.label(),
        );
        if let Some((eager, gated)) = eager.first_b_us.zip(gated.first_b_us) {
            println!("  added gate wait: {} µs", gated - eager);
        }
        if let Some(timeout) = gated.timeout_us {
            println!("  gated timeout: +{timeout} µs (no B write)");
        }
    }

    println!(
        "Matrix ({} schedules, checked per input and synthetic write):",
        rows.len()
    );
    for policy in POLICIES {
        let [ok, risk, hold] = totals(&rows, policy);
        println!("{} ok={ok} risk={risk} hold={hold}", policy_label(policy));
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("day1: {error}");
            ExitCode::FAILURE
        }
    }
}
