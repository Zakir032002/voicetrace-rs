use std::{ffi::OsString, path::PathBuf, time::Duration};

use vt_wire::peer::{MAX_ACK_DELAY_MS, Profile, Target, observe};

use crate::replay::{create_output_dir, write_new};

pub(super) const USAGE: &str = "usage: vt test ws://NUMERIC_LOOPBACK:PORT/PATH --profile vobiz-barge-in [--fixture python-example-v1] [--ack-delay-ms MS|none] --out NEW_DIRECTORY";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<u8, &'static str> {
    let url = args.next().ok_or(USAGE)?;
    let target = Target::parse(url.to_str().ok_or(USAGE)?)?;
    let mut profile_seen = false;
    let mut fixture = false;
    let mut ack_delay = None;
    let mut out = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--profile") if !profile_seen => {
                if args.next().as_deref() != Some("vobiz-barge-in".as_ref()) {
                    return Err(USAGE);
                }
                profile_seen = true;
            }
            Some("--fixture") if !fixture => {
                if args.next().as_deref() != Some("python-example-v1".as_ref()) {
                    return Err(USAGE);
                }
                fixture = true;
            }
            Some("--ack-delay-ms") if ack_delay.is_none() => {
                let value = args.next().ok_or(USAGE)?;
                ack_delay = Some(match value.to_str() {
                    Some("none") => None,
                    Some(value) => Some(Duration::from_millis(
                        value
                            .parse::<u64>()
                            .ok()
                            .filter(|&ms| ms <= MAX_ACK_DELAY_MS)
                            .ok_or(USAGE)?,
                    )),
                    None => return Err(USAGE),
                });
            }
            Some("--out") if out.is_none() => out = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            _ => return Err(USAGE),
        }
    }
    if !profile_seen {
        return Err(USAGE);
    }
    let out = out.ok_or(USAGE)?;
    create_output_dir(&out)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime unavailable")?;
    let evidence = runtime.block_on(observe(
        target,
        Profile {
            fixture,
            ack_delay: ack_delay.unwrap_or(Some(Duration::ZERO)),
        },
    ));
    let report = vt_audit::peer::evaluate(&evidence);

    let mut log = Vec::new();
    for row in evidence.rows() {
        serde_json::to_writer(&mut log, row).map_err(|_| "could not encode peer observations")?;
        log.push(b'\n');
    }
    let mut json =
        serde_json::to_vec_pretty(&report).map_err(|_| "could not encode peer report")?;
    json.push(b'\n');
    write_new(&out.join("peer.jsonl"), &log)?;
    write_new(&out.join("report.json"), &json)?;

    println!(
        "{} {} | external loopback",
        report.verdict.label(),
        report.code
    );
    Ok(report.verdict.exit_code())
}
