use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::ExitCode,
};

use tokio::net::TcpListener;
use vt_wire::{Outcome, serve, serve_once_captured};

mod external_peer;
mod replay;
mod report;
mod shrink;

const SERVE_USAGE: &str =
    "usage: vt serve --local [--bind 127.0.0.1:8080] [--once [--summary PATH] [--trace PATH]]";
const AUDIT_USAGE: &str = "usage: vt audit PATH [--json]";
const TRACE_STAGE_PREFIX: &str = ".vt-trace-stage-";

struct Options {
    bind: SocketAddrV4,
    once: bool,
    summary: Option<PathBuf>,
    trace: Option<PathBuf>,
}

fn parse_serve(mut args: impl Iterator<Item = OsString>) -> Result<Options, &'static str> {
    let mut local = false;
    let mut bind = None;
    let mut once = false;
    let mut summary = None;
    let mut trace = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--local") if !local => local = true,
            Some("--bind") if bind.is_none() => {
                bind = Some(
                    args.next()
                        .and_then(|value| value.to_str()?.parse::<SocketAddrV4>().ok())
                        .filter(|addr| addr.ip().is_loopback())
                        .ok_or("bind must be an IPv4 loopback address")?,
                );
            }
            Some("--once") if !once => once = true,
            Some("--summary") if summary.is_none() => {
                summary = Some(args.next().map(PathBuf::from).ok_or(SERVE_USAGE)?);
            }
            Some("--trace") if trace.is_none() => {
                trace = Some(args.next().map(PathBuf::from).ok_or(SERVE_USAGE)?);
            }
            _ => return Err(SERVE_USAGE),
        }
    }
    if !local || (!once && (summary.is_some() || trace.is_some())) {
        return Err(SERVE_USAGE);
    }
    if let Some(trace_path) = &trace {
        let trace_target = output_path(trace_path)?;
        if is_staged_trace(trace_path) {
            return Err("trace path uses reserved staging name");
        }
        if let Some(summary_path) = &summary
            && output_path(summary_path)? == trace_target
        {
            return Err("summary and trace paths collide");
        }
        match fs::symlink_metadata(trace_target) {
            Ok(_) => return Err("trace target already exists"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err("trace target unavailable"),
        }
    }
    Ok(Options {
        bind: bind.unwrap_or(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080)),
        once,
        summary,
        trace,
    })
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn output_path(path: &Path) -> Result<PathBuf, &'static str> {
    let name = path.file_name().ok_or("invalid output path")?;
    let parent = fs::canonicalize(parent(path)).map_err(|_| "output directory unavailable")?;
    Ok(parent.join(name))
}

fn is_staged_trace(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.as_encoded_bytes()
            .starts_with(TRACE_STAGE_PREFIX.as_bytes())
    })
}

fn publish_trace(trace: &vt_trace::Trace, path: &Path) -> io::Result<()> {
    let mut file = tempfile::Builder::new()
        .prefix(TRACE_STAGE_PREFIX)
        .tempfile_in(parent(path))?;
    trace.write(&mut file)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}

fn write_summary(path: &Path, report: &vt_wire::Summary, traced: bool) -> io::Result<()> {
    let mut json = serde_json::to_vec_pretty(report)?;
    json.push(b'\n');
    if traced {
        // Replace the name itself. A summary symlink must never follow through
        // to a trace that has just been published under a different name.
        let mut file = tempfile::NamedTempFile::new_in(parent(path))?;
        file.write_all(&json)?;
        file.flush()?;
        file.persist(path)?;
    } else {
        fs::write(path, json)?;
    }
    Ok(())
}

async fn run_serve(options: Options) -> Result<ExitCode, &'static str> {
    let listener = TcpListener::bind(options.bind)
        .await
        .map_err(|_| "bind failed")?;
    let addr = listener
        .local_addr()
        .map_err(|_| "bound address unavailable")?;
    eprintln!("listening on http://{addr}");

    let traced = options.trace.is_some();
    let (report, trace_result) = if let Some(path) = options.trace {
        let evidence = serve_once_captured(listener)
            .await
            .map_err(|_| "service failed")?;
        let result = evidence
            .trace
            .ok_or("trace unavailable")
            .and_then(|trace| publish_trace(&trace, &path).map_err(|_| "trace write failed"));
        (evidence.summary, result)
    } else {
        let Some(report) = serve(listener, options.once)
            .await
            .map_err(|_| "service failed")?
        else {
            return Ok(ExitCode::SUCCESS);
        };
        (report, Ok(()))
    };

    let summary_result = options.summary.map_or(Ok(()), |path| {
        write_summary(&path, &report, traced).map_err(|_| "report write failed")
    });
    eprintln!("session outcome: {:?}", report.outcome);
    trace_result?;
    summary_result?;
    Ok(if report.outcome == Outcome::Completed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn audit_file(path: &Path) -> vt_audit::Report {
    let Ok(path) = fs::canonicalize(path) else {
        return vt_audit::Report::invalid("read_failed");
    };
    if is_staged_trace(&path) {
        return vt_audit::Report::invalid("unpublished_trace");
    }
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        _ => return vt_audit::Report::invalid("read_failed"),
    }
    match File::open(path) {
        Ok(file) => vt_audit::check(file),
        Err(_) => vt_audit::Report::invalid("read_failed"),
    }
}

fn run_audit(mut args: impl Iterator<Item = OsString>) -> Result<ExitCode, &'static str> {
    let path = args.next().map(PathBuf::from).ok_or(AUDIT_USAGE)?;
    let json = match args.next() {
        None => false,
        Some(arg) if arg == "--json" && args.next().is_none() => true,
        _ => return Err(AUDIT_USAGE),
    };
    let report = audit_file(&path);
    let mut out = io::stdout().lock();
    if json {
        serde_json::to_writer(&mut out, &report).map_err(|_| "audit output failed")?;
        writeln!(out).map_err(|_| "audit output failed")?;
    } else {
        writeln!(out, "{report}").map_err(|_| "audit output failed")?;
    }
    Ok(ExitCode::from(report.verdict.exit_code()))
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let (result, failure) = match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("audit") => (run_audit(args), ExitCode::from(2)),
        Some("test") => {
            return match external_peer::run(args) {
                Ok(code) => ExitCode::from(code),
                Err(label) => {
                    eprintln!("vt: {label}");
                    ExitCode::from(2)
                }
            };
        }
        Some(command @ ("replay" | "shrink" | "demo")) => {
            let run = match command {
                "replay" => replay::run,
                "shrink" => shrink::shrink,
                _ => shrink::demo,
            };
            return match run(args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("vt: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        Some("serve") => (
            parse_serve(args).and_then(|options| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| "runtime unavailable")?
                    .block_on(run_serve(options))
            }),
            ExitCode::FAILURE,
        ),
        _ => {
            eprintln!(
                "{SERVE_USAGE}\n{AUDIT_USAGE}\n{}\n{}\n{}\n{}",
                replay::USAGE,
                shrink::SHRINK_USAGE,
                shrink::DEMO_USAGE,
                external_peer::USAGE
            );
            return ExitCode::FAILURE;
        }
    };
    result.unwrap_or_else(|label| {
        eprintln!("vt: {label}");
        failure
    })
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::*;

    #[test]
    fn summary_trace_collision_is_rejected_before_binding() {
        let work = tempfile::tempdir().unwrap();
        let trace = work.path().join("session");
        let summary = work.path().join("./session");
        let flags = [
            "--local".into(),
            "--once".into(),
            "--trace".into(),
            trace.into(),
            "--summary".into(),
            summary.into(),
        ];
        assert!(matches!(
            parse_serve(flags.into_iter()),
            Err("summary and trace paths collide")
        ));
    }

    #[test]
    fn repeated_publication_never_clobbers_an_existing_file() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("session.jsonl");
        fs::write(&path, b"keep me").unwrap();
        let trace = vt_trace::Recorder::new(vt_trace::Source::Synthetic, NonZeroU64::MIN, 1)
            .finish(0, vt_trace::Outcome::Disconnected);
        assert!(publish_trace(&trace, &path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep me");
        assert_eq!(fs::read_dir(work.path()).unwrap().count(), 1);
    }
}
