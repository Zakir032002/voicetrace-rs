use std::{ffi::OsString, path::PathBuf, time::Duration};

use vt_wire::peer::{
    AudioDiagnostics, MAX_ACK_DELAY_MS, ObservationProfile, Profile, Target, observe_session,
};

use crate::replay::{create_output_dir, write_new};

pub(super) const USAGE: &str = "usage: vt test ws://NUMERIC_LOOPBACK:PORT/PATH --profile vobiz-barge-in [[--fixture python-example-v1] [--ack-delay-ms MS|none] | --fixture two-clear-v1 --ack-delays-ms MS|none,MS|none] [--audio-diagnostics] --out NEW_DIRECTORY";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fixture {
    PythonExample,
    TwoClear,
}

fn parse_delay(value: &str) -> Result<Option<Duration>, &'static str> {
    match value {
        "none" => Ok(None),
        number => number
            .parse::<u64>()
            .ok()
            .filter(|&ms| ms <= MAX_ACK_DELAY_MS)
            .map(|ms| Some(Duration::from_millis(ms)))
            .ok_or(USAGE),
    }
}

fn parse_delays(value: &str) -> Result<[Option<Duration>; 2], &'static str> {
    let (first, second) = value.split_once(',').ok_or(USAGE)?;
    let entry = |s: &str| {
        if s == "none" || (!s.is_empty() && s.bytes().all(|byte| byte.is_ascii_digit())) {
            parse_delay(s)
        } else {
            Err(USAGE)
        }
    };
    Ok([entry(first)?, entry(second)?])
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<u8, &'static str> {
    let url = args.next().ok_or(USAGE)?;
    let target = Target::parse(url.to_str().ok_or(USAGE)?)?;
    let mut profile_seen = false;
    let mut fixture = None;
    let mut ack_delay = None;
    let mut ack_delays = None;
    let mut audio_diagnostics = false;
    let mut out = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--profile") if !profile_seen => {
                if args.next().as_deref() != Some("vobiz-barge-in".as_ref()) {
                    return Err(USAGE);
                }
                profile_seen = true;
            }
            Some("--fixture") if fixture.is_none() => {
                fixture = Some(
                    match args.next().as_deref().and_then(|value| value.to_str()) {
                        Some("python-example-v1") => Fixture::PythonExample,
                        Some("two-clear-v1") => Fixture::TwoClear,
                        _ => return Err(USAGE),
                    },
                );
            }
            Some("--ack-delay-ms") if ack_delay.is_none() && ack_delays.is_none() => {
                let value = args.next().ok_or(USAGE)?;
                ack_delay = Some(parse_delay(value.to_str().ok_or(USAGE)?)?);
            }
            Some("--ack-delays-ms") if ack_delay.is_none() && ack_delays.is_none() => {
                let value = args.next().ok_or(USAGE)?;
                ack_delays = Some(parse_delays(value.to_str().ok_or(USAGE)?)?);
            }
            Some("--audio-diagnostics") if !audio_diagnostics => audio_diagnostics = true,
            Some("--out") if out.is_none() => out = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            _ => return Err(USAGE),
        }
    }
    if !profile_seen || (fixture == Some(Fixture::TwoClear)) != ack_delays.is_some() {
        return Err(USAGE);
    }
    let out = out.ok_or(USAGE)?;
    create_output_dir(&out)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime unavailable")?;
    let mode = if let Some(delays) = ack_delays {
        ObservationProfile::Two(delays)
    } else {
        ObservationProfile::Single(Profile {
            fixture: fixture == Some(Fixture::PythonExample),
            ack_delay: ack_delay.unwrap_or(Some(Duration::ZERO)),
        })
    };
    let mut audio = audio_diagnostics.then(AudioDiagnostics::default);
    let evidence = runtime.block_on(observe_session(target, mode, audio.as_mut()));
    let (json, verdict, code) = if let Some(delays) = ack_delays {
        let report = vt_audit::peer::evaluate_two(&evidence, delays.map(|delay| delay.is_none()));
        (
            serde_json::to_vec_pretty(&report),
            report.verdict,
            report.code,
        )
    } else {
        let report = vt_audit::peer::evaluate(&evidence);
        (
            serde_json::to_vec_pretty(&report),
            report.verdict,
            report.code,
        )
    };

    let mut log = Vec::new();
    for row in evidence.rows() {
        serde_json::to_writer(&mut log, row).map_err(|_| "could not encode peer observations")?;
        log.push(b'\n');
    }
    let mut json = json.map_err(|_| "could not encode peer report")?;
    json.push(b'\n');
    write_new(&out.join("peer.jsonl"), &log)?;
    write_new(&out.join("report.json"), &json)?;
    if let Some(audio) = audio {
        let mut json =
            serde_json::to_vec_pretty(&audio).map_err(|_| "could not encode audio diagnostics")?;
        json.push(b'\n');
        write_new(&out.join("audio.json"), &json)?;
    }

    println!("{} {} | external loopback", verdict.label(), code);
    Ok(verdict.exit_code())
}
