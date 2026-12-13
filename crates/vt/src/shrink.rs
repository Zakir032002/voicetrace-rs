use std::{ffi::OsString, fs, path::PathBuf};

use vt_audit::Verdict;
use vt_lab::shrink::{Finding, Termination, reduce};

use crate::{audit_file, parent, replay, report};

const DEFAULT_SEED: u64 = 42;
const DEFAULT_BUDGET: usize = 250;
const NOISY: &[u8] = include_bytes!("../../../fixtures/noisy.toml");
pub(super) const SHRINK_USAGE: &str =
    "usage: vt shrink SCENARIO --out FILE [--seed INTEGER] [--budget INTEGER]";
pub(super) const DEMO_USAGE: &str = "usage: vt demo --out DIRECTORY";

pub(super) fn shrink(mut args: impl Iterator<Item = OsString>) -> Result<(), String> {
    let input = args.next().map(PathBuf::from).ok_or(SHRINK_USAGE)?;
    let mut out = None;
    let mut seed = None;
    let mut budget = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--out") if out.is_none() => {
                out = Some(PathBuf::from(args.next().ok_or(SHRINK_USAGE)?))
            }
            Some("--seed") if seed.is_none() => {
                seed = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse().ok())
                        .ok_or(SHRINK_USAGE)?,
                );
            }
            Some("--budget") if budget.is_none() => {
                budget = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse().ok())
                        .ok_or(SHRINK_USAGE)?,
                );
            }
            _ => return Err(SHRINK_USAGE.into()),
        }
    }
    let out = out.ok_or(SHRINK_USAGE)?;
    let original = replay::read_scenario(&input)?;
    let reduction = reduce(
        &original,
        seed.unwrap_or(DEFAULT_SEED),
        budget.unwrap_or(DEFAULT_BUDGET),
    )
    .map_err(|error| error.to_string())?;
    fs::create_dir_all(parent(&out)).map_err(|_| "could not create reduced scenario parent")?;
    replay::write_new(&out, reduction.reduced_bytes())?;

    let finding = reduction
        .verify_exports(
            &replay::read_scenario(&input)?,
            &replay::read_scenario(&out)?,
        )
        .map_err(|error| error.to_string())?;
    print_finding(&finding);
    Ok(())
}

pub(super) fn demo(mut args: impl Iterator<Item = OsString>) -> Result<(), String> {
    if args.next().as_deref() != Some("--out".as_ref()) {
        return Err(DEMO_USAGE.into());
    }
    let out = args.next().map(PathBuf::from).ok_or(DEMO_USAGE)?;
    if args.next().is_some() {
        return Err(DEMO_USAGE.into());
    }

    let reduction =
        reduce(NOISY, DEFAULT_SEED, DEFAULT_BUDGET).map_err(|error| error.to_string())?;
    replay::create_output_dir(&out)?;
    let original = out.join("original.toml");
    let reduced = out.join("reduced.toml");
    replay::write_new(&original, reduction.original_bytes())?;
    replay::write_new(&reduced, reduction.reduced_bytes())?;

    let finding = reduction
        .verify_exports(
            &replay::read_scenario(&original)?,
            &replay::read_scenario(&reduced)?,
        )
        .map_err(|error| error.to_string())?;
    if finding.stats.original_input_count == 0
        || finding.stats.reduced_input_count != 0
        || finding.stats.termination != Termination::OneMinimal
    {
        return Err("demo did not verify removal of all noisy inputs".into());
    }
    replay::publish_pair(&out.join("original"), &finding.original.comparison)?;
    let reduced_dir = out.join("reduced");
    replay::publish_pair(&reduced_dir, &finding.reduced.comparison)?;

    let eager = audit_file(&reduced_dir.join("eager.jsonl"));
    let gated = audit_file(&reduced_dir.join("gated.jsonl"));
    if (eager.verdict, eager.code) != (Verdict::Fail, "early_write")
        || (gated.verdict, gated.code) != (Verdict::Pass, "normal_release")
        || eager != finding.reduced.comparison.eager.audit
        || gated != finding.reduced.comparison.gated.audit
    {
        return Err("exported traces failed the independent demo checks".into());
    }

    let mut json = serde_json::to_vec_pretty(&finding).map_err(|_| "could not encode finding")?;
    json.push(b'\n');
    replay::write_new(&out.join("finding.json"), &json)?;
    replay::write_new(
        &out.join("report.html"),
        report::render(&finding).as_bytes(),
    )?;
    print_finding(&finding);
    Ok(())
}

fn print_finding(finding: &Finding) {
    let stats = &finding.stats;
    println!(
        "Synthetic reduction | {} → {} optional inputs | {} | minimality {}",
        stats.original_input_count,
        stats.reduced_input_count,
        stats.termination.label(),
        stats.minimality
    );
    println!(
        "Candidate attempts {}/{} | cache hits {}",
        stats.attempts, stats.budget, stats.cache_hits
    );
    for run in [
        &finding.reduced.comparison.eager,
        &finding.reduced.comparison.gated,
    ] {
        println!("{} | {}", run.producer, run.audit);
    }
}
