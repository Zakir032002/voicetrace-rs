use std::{
    ffi::OsString,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(super) const USAGE: &str = "usage: vt replay SCENARIO --out DIRECTORY [--seed INTEGER]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), String> {
    let scenario = args.next().map(PathBuf::from).ok_or(USAGE)?;
    let mut out = None;
    let mut seed = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--out") if out.is_none() => out = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            Some("--seed") if seed.is_none() => {
                seed = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse().ok())
                        .ok_or(USAGE)?,
                );
            }
            _ => return Err(USAGE.into()),
        }
    }
    let out = out.ok_or(USAGE)?;
    let input = read_scenario(&scenario)?;
    let comparison =
        vt_lab::replay(&input, seed.unwrap_or_default()).map_err(|error| error.to_string())?;
    publish_pair(&out, &comparison)?;

    println!("Synthetic replay | times relative to the interrupt");
    for run in [&comparison.eager, &comparison.gated] {
        let t = &run.timing;
        println!(
            "{} | ready {} | clear receipt {} | matching ack observed {} | qualifying ack {} | first B {} | timeout {}",
            run.producer,
            time(t.ready_us),
            time(t.clear_receipt_us),
            time(t.matching_ack_received_us),
            time(t.qualifying_ack_us),
            time(t.first_b_written_us),
            time(t.timeout_us),
        );
        println!("{} audit | {}", run.producer, run.audit);
    }
    println!("Added gate wait {}", time(comparison.added_wait_us));
    Ok(())
}

pub(super) fn read_scenario(path: &Path) -> Result<Vec<u8>, &'static str> {
    let mut input = Vec::new();
    File::open(path)
        .and_then(|file| {
            file.take((vt_lab::MAX_SCENARIO_BYTES + 1) as u64)
                .read_to_end(&mut input)
        })
        .map_err(|_| "could not read replay scenario")?;
    Ok(input)
}

pub(super) fn create_output_dir(out: &Path) -> Result<(), &'static str> {
    fs::create_dir_all(super::parent(out)).map_err(|_| "could not create replay output parent")?;
    fs::create_dir(out).map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => "replay output directory already exists",
        _ => "could not create replay output directory",
    })
}

pub(super) fn publish_pair(
    out: &Path,
    comparison: &vt_lab::Comparison,
) -> Result<(), &'static str> {
    let mut manifest =
        serde_json::to_vec_pretty(comparison).map_err(|_| "could not encode comparison")?;
    manifest.push(b'\n');
    create_output_dir(out)?;
    write_new(&out.join("eager.jsonl"), &comparison.eager.trace)?;
    write_new(&out.join("gated.jsonl"), &comparison.gated.trace)?;
    write_new(&out.join("comparison.json"), &manifest)
}

pub(super) fn write_new(path: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    File::options()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .map_err(|_| "could not publish replay evidence")
}

fn time(us: Option<u64>) -> String {
    us.map_or_else(|| "absent".into(), |us| format!("+{us} us"))
}
