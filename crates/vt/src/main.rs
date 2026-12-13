use std::{
    env,
    net::{Ipv4Addr, SocketAddrV4},
    path::PathBuf,
    process::ExitCode,
};

use tokio::net::TcpListener;
use vt_wire::{Outcome, serve};

const USAGE: &str = "usage: vt serve --local [--bind 127.0.0.1:8080] [--once [--summary PATH]]";

struct Options {
    bind: SocketAddrV4,
    once: bool,
    summary: Option<PathBuf>,
}

fn parse() -> Result<Options, &'static str> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some("serve".as_ref()) {
        return Err(USAGE);
    }
    let mut local = false;
    let mut bind = None;
    let mut once = false;
    let mut summary = None;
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
                summary = Some(args.next().map(PathBuf::from).ok_or(USAGE)?);
            }
            _ => return Err(USAGE),
        }
    }
    if !local || (summary.is_some() && !once) {
        return Err(USAGE);
    }
    Ok(Options {
        bind: bind.unwrap_or(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080)),
        once,
        summary,
    })
}

async fn run() -> Result<bool, &'static str> {
    let options = parse()?;
    let listener = TcpListener::bind(options.bind)
        .await
        .map_err(|_| "bind failed")?;
    let addr = listener
        .local_addr()
        .map_err(|_| "bound address unavailable")?;
    eprintln!("listening on http://{addr}");
    if let Some(report) = serve(listener, options.once)
        .await
        .map_err(|_| "service failed")?
    {
        if let Some(path) = options.summary {
            let mut json =
                serde_json::to_vec_pretty(&report).map_err(|_| "report encoding failed")?;
            json.push(b'\n');
            std::fs::write(path, json).map_err(|_| "report write failed")?;
        }
        eprintln!("session outcome: {:?}", report.outcome);
        return Ok(report.outcome == Outcome::Completed);
    }
    Ok(true)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(label) => {
            eprintln!("vt: {label}");
            ExitCode::FAILURE
        }
    }
}
