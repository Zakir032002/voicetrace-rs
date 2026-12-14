//! Local, single-session Vobiz-compatible WebSocket service.

mod audio;
pub mod peer;
mod protocol;
mod report;
mod session;

use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    extract::{State, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{net::TcpListener, sync::oneshot, task::JoinSet, time::timeout};

pub use audio::encode_mulaw_audioop_312;
pub use report::{Outcome, Summary};

const MAX_HTTP_CONNECTIONS: usize = 16;
const UPGRADE_LIMIT: Duration = Duration::from_secs(2);

/// The summary and optional ledger from the same upgraded connection.
pub struct Capture {
    pub summary: Summary,
    pub trace: Option<vt_trace::Trace>,
}

struct Service {
    once: bool,
    capture: bool,
    occupied: AtomicBool,
    generation: AtomicU64,
    report: Mutex<Option<oneshot::Sender<Capture>>>,
}

struct Reservation(Arc<Service>);

impl Drop for Reservation {
    fn drop(&mut self) {
        // The once service keeps its slot after a completed upgrade. A failed
        // upgrade returns the slot, so a malformed handshake cannot consume it.
        if !self.0.once || self.0.report.lock().expect("report lock").is_some() {
            self.0.occupied.store(false, Ordering::Release);
        }
    }
}

async fn media(State(service): State<Arc<Service>>, ws: WebSocketUpgrade) -> Response {
    if service.occupied.swap(true, Ordering::AcqRel) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let reservation = Reservation(service);
    ws.max_frame_size(protocol::MAX_FRAME_BYTES)
        .max_message_size(protocol::MAX_FRAME_BYTES)
        .max_write_buffer_size(256 * 1024)
        .on_upgrade(move |socket| async move {
            let service = &reservation.0;
            let generation = service.generation.fetch_add(1, Ordering::Relaxed) + 1;
            let summary = session::run(socket, generation, service.capture).await;
            if let Some(tx) = service.report.lock().expect("report lock").take() {
                let _ = tx.send(summary);
            }
            drop(reservation);
        })
}

/// Serve IPv4 loopback only. In once mode return the first upgraded session's report.
pub async fn serve(listener: TcpListener, once: bool) -> io::Result<Option<Summary>> {
    Ok(serve_inner(listener, once, false)
        .await?
        .map(|capture| capture.summary))
}

/// Serve one upgraded connection and retain its bounded redacted trace.
pub async fn serve_once_captured(listener: TcpListener) -> io::Result<Capture> {
    serve_inner(listener, true, true)
        .await?
        .ok_or_else(|| io::Error::other("no session evidence"))
}

async fn serve_inner(
    listener: TcpListener,
    once: bool,
    capture: bool,
) -> io::Result<Option<Capture>> {
    if !matches!(listener.local_addr()?, std::net::SocketAddr::V4(addr) if addr.ip().is_loopback())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPv4 loopback required",
        ));
    }
    let (report_tx, mut report_rx) = oneshot::channel();
    let service = Arc::new(Service {
        once,
        capture,
        occupied: AtomicBool::new(false),
        generation: AtomicU64::new(0),
        report: Mutex::new(once.then_some(report_tx)),
    });
    let router = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/media", get(media))
        .with_state(service);

    // The HTTP task finishes on upgrade. The upgraded socket has its own
    // lifetime and one session reservation per service.
    let mut http_tasks = JoinSet::new();
    loop {
        tokio::select! {
            report = &mut report_rx, if once => {
                let summary = report.map_err(|_| io::Error::other("session report unavailable"))?;
                http_tasks.shutdown().await;
                return Ok(Some(summary));
            }
            connected = listener.accept(), if http_tasks.len() < MAX_HTTP_CONNECTIONS => {
                let (stream, _) = connected?;
                let _ = stream.set_nodelay(true);
                let service = TowerToHyperService::new(router.clone());
                http_tasks.spawn(async move {
                    let mut builder = http1::Builder::new();
                    builder.timer(TokioTimer::new()).header_read_timeout(UPGRADE_LIMIT).keep_alive(false);
                    let connection = builder.serve_connection(TokioIo::new(stream), service).with_upgrades();
                    let _ = timeout(UPGRADE_LIMIT, connection).await;
                });
            }
            Some(finished) = http_tasks.join_next(), if !http_tasks.is_empty() => {
                finished.map_err(|_| io::Error::other("HTTP task failed"))?;
            }
        }
    }
}
