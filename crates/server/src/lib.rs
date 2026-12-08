//! Proofboard server: WebSocket sync for collaborative boards.

pub mod room;
pub mod store;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use proofboard_core::{decode, ClientMsg};
use room::{RoomMsg, Rooms, CONN_QUEUE};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use store::Store;
use tokio::sync::{mpsc, oneshot};

/// Counters exported at /metrics in Prometheus text format.
#[derive(Default)]
pub struct Metrics {
    pub connections: AtomicU64,
    pub rooms: AtomicU64,
    pub ops_in: AtomicU64,
    pub ops_applied: AtomicU64,
    pub ops_out: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub commits: AtomicU64,
    pub commit_micros: AtomicU64,
    pub slow_drops: AtomicU64,
    pub snapshots: AtomicU64,
    pub snapshot_welcomes: AtomicU64,
    pub bad_messages: AtomicU64,
    pub rejected: AtomicU64,
    next_conn: AtomicU64,
}

impl Metrics {
    fn render(&self) -> String {
        let g = |name: &str, help: &str, kind: &str, v: u64| {
            format!("# HELP proofboard_{name} {help}\n# TYPE proofboard_{name} {kind}\nproofboard_{name} {v}\n")
        };
        let c = &self;
        [
            g(
                "connections",
                "Open WebSocket connections.",
                "gauge",
                c.connections.load(Relaxed),
            ),
            g(
                "rooms_loaded",
                "Boards held in memory.",
                "gauge",
                c.rooms.load(Relaxed),
            ),
            g(
                "ops_received_total",
                "Ops received from clients.",
                "counter",
                c.ops_in.load(Relaxed),
            ),
            g(
                "ops_applied_total",
                "New ops applied and stored.",
                "counter",
                c.ops_applied.load(Relaxed),
            ),
            g(
                "ops_sent_total",
                "Ops sent to clients.",
                "counter",
                c.ops_out.load(Relaxed),
            ),
            g(
                "bytes_received_total",
                "WebSocket bytes received.",
                "counter",
                c.bytes_in.load(Relaxed),
            ),
            g(
                "bytes_sent_total",
                "WebSocket bytes queued to clients.",
                "counter",
                c.bytes_out.load(Relaxed),
            ),
            g(
                "commits_total",
                "Storage commits (each may hold many ops).",
                "counter",
                c.commits.load(Relaxed),
            ),
            g(
                "commit_seconds_total",
                "Time spent waiting on storage commits.",
                "counter",
                0,
            )
            .replace(
                " 0\n",
                &format!(" {}\n", c.commit_micros.load(Relaxed) as f64 / 1e6),
            ),
            g(
                "sqlite_transactions_total",
                "SQLite commits (one fsync each).",
                "counter",
                store::SQLITE_TXNS.load(Relaxed),
            ),
            g(
                "snapshots_total",
                "Board snapshots stored (history compacted).",
                "counter",
                c.snapshots.load(Relaxed),
            ),
            g(
                "snapshot_welcomes_total",
                "Joins served with a snapshot instead of ops.",
                "counter",
                c.snapshot_welcomes.load(Relaxed),
            ),
            g(
                "rejected_messages_total",
                "Messages over a size or rate limit (connection closed).",
                "counter",
                c.rejected.load(Relaxed),
            ),
            g(
                "slow_client_drops_total",
                "Connections dropped for falling behind.",
                "counter",
                c.slow_drops.load(Relaxed),
            ),
            g(
                "bad_messages_total",
                "Undecodable client messages.",
                "counter",
                c.bad_messages.load(Relaxed),
            ),
        ]
        .concat()
    }
}

#[derive(Clone)]
pub struct AppState {
    pub rooms: Arc<Rooms>,
}

pub fn valid_room(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Ops per second a connection may send on average. Generous: a fast
/// drawer produces tens per second.
pub const MAX_OPS_PER_SEC: f64 = 2_000.0;
/// Burst allowance, so a long offline session can upload in one go.
pub const MAX_OPS_BURST: f64 = 50_000.0;
/// Limits on a single op, so one message can't make every replica do
/// unbounded work.
pub const MAX_STROKE_POINTS: usize = 20_000;
pub const MAX_TEXT_CHARS: usize = 20_000;

/// Check a client message against the per-op limits; returns its cost in
/// rate-limit tokens (at least 1, so floods of small messages count too).
pub fn validate(msg: &ClientMsg) -> Result<f64, &'static str> {
    use proofboard_core::OpKind;
    let drawing_ok = |p: &proofboard_core::Presence| {
        p.name.len() <= 64
            && p.drawing
                .as_ref()
                .is_none_or(|d| d.2.len() <= 2 * MAX_STROKE_POINTS)
    };
    match msg {
        ClientMsg::Hello { presence, .. } | ClientMsg::Presence(presence) => {
            if drawing_ok(presence) {
                Ok(1.0)
            } else {
                Err("presence too large")
            }
        }
        ClientMsg::Ops(ops) => {
            for op in ops {
                let ok = match &op.kind {
                    OpKind::Stroke { pts, .. } => pts.len() <= 2 * MAX_STROKE_POINTS,
                    OpKind::Insert { text, .. } => text.chars().count() <= MAX_TEXT_CHARS,
                    OpKind::Delete { chars, .. } => chars.len() <= MAX_TEXT_CHARS,
                    _ => true,
                };
                if !ok {
                    return Err("op too large");
                }
            }
            Ok((ops.len() as f64).max(1.0))
        }
    }
}

/// Token bucket: `rate` tokens per second, holding at most `burst`.
pub struct Bucket {
    tokens: f64,
    rate: f64,
    burst: f64,
    last: std::time::Instant,
}

impl Bucket {
    pub fn new(rate: f64, burst: f64) -> Self {
        Bucket {
            tokens: burst,
            rate,
            burst,
            last: std::time::Instant::now(),
        }
    }
    pub fn take(&mut self, n: f64) -> bool {
        let now = std::time::Instant::now();
        self.tokens =
            (self.tokens + self.rate * now.duration_since(self.last).as_secs_f64()).min(self.burst);
        self.last = now;
        if self.tokens >= n {
            self.tokens -= n;
            true
        } else {
            false
        }
    }
}

/// Largest message accepted from a client (a big paste or a long offline session).
pub const MAX_MESSAGE: usize = 8 << 20;

/// Default history length before a board is snapshotted and compacted.
pub const COMPACT_EVERY: usize = 10_000;

pub fn router(store: Store, static_dir: Option<&str>) -> Router {
    router_with(store, static_dir, COMPACT_EVERY)
}

pub fn router_with(store: Store, static_dir: Option<&str>, compact_every: usize) -> Router {
    let metrics = Arc::new(Metrics::default());
    let state = AppState {
        rooms: Rooms::new(Arc::new(store), metrics, compact_every),
    };
    let mut app = Router::new()
        .route("/ws/{room}", get(ws_handler))
        .route("/api/rooms/{room}", get(room_stats))
        .route("/metrics", get(metrics_handler))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(state);
    if let Some(dir) = static_dir {
        // Board URLs like /b/<room> are client-side routes: serve the app.
        let index = format!("{dir}/index.html");
        app = app.fallback_service(
            tower_http::services::ServeDir::new(dir)
                .fallback(tower_http::services::ServeFile::new(index)),
        );
    }
    app
}

async fn metrics_handler(State(s): State<AppState>) -> String {
    s.rooms.metrics.render()
}

async fn room_stats(State(s): State<AppState>, Path(room): Path<String>) -> Response {
    if !valid_room(&room) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let (tx, rx) = oneshot::channel();
    s.rooms.send(&room, RoomMsg::Stats(tx));
    match rx.await {
        Ok(st) => Json(st).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(s): State<AppState>,
    Path(room): Path<String>,
) -> Response {
    if !valid_room(&room) {
        return (
            StatusCode::BAD_REQUEST,
            "room names are 1-64 letters, digits, - or _",
        )
            .into_response();
    }
    ws.max_message_size(MAX_MESSAGE)
        .on_upgrade(move |sock| connection(sock, s, room))
}

async fn connection(sock: WebSocket, s: AppState, room: String) {
    let conn = s.rooms.metrics.next_conn.fetch_add(1, Relaxed);
    let (mut sink, mut stream) = sock.split();
    let (tx, mut rx) = mpsc::channel(CONN_QUEUE);
    let err_tx = tx.clone(); // to tell the client why we close
    s.rooms.send(&room, RoomMsg::Join { conn, tx });
    let mut bucket = Bucket::new(MAX_OPS_PER_SEC, MAX_OPS_BURST);

    // Writer: the room pushes encoded messages; this task owns the socket's
    // send half. When the room drops our sender (slow client), it ends.
    let mut writer = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if sink.send(Message::Binary(bytes)).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Binary(b) => {
                s.rooms.metrics.bytes_in.fetch_add(b.len() as u64, Relaxed);
                let msg = match decode::<ClientMsg>(&b) {
                    Ok(m) => m,
                    Err(_) => {
                        s.rooms.metrics.bad_messages.fetch_add(1, Relaxed);
                        break;
                    }
                };
                let verdict = validate(&msg).and_then(|cost| {
                    if bucket.take(cost) {
                        Ok(())
                    } else {
                        Err("rate limit exceeded")
                    }
                });
                if let Err(why) = verdict {
                    s.rooms.metrics.rejected.fetch_add(1, Relaxed);
                    let _ = err_tx.try_send(axum::body::Bytes::from(proofboard_core::encode(
                        &proofboard_core::ServerMsg::Error(why.into()),
                    )));
                    break;
                }
                s.rooms.send(&room, RoomMsg::Client { conn, msg });
            }
            Message::Close(_) => break,
            _ => {}
        }
        if writer.is_finished() {
            break;
        }
    }
    s.rooms.send(&room, RoomMsg::Leave { conn });
    // Let the writer flush (an error message, say) before closing.
    drop(err_tx);
    if tokio::time::timeout(std::time::Duration::from_millis(500), &mut writer)
        .await
        .is_err()
    {
        writer.abort();
    }
}

/// Bind and serve; returns the bound address (useful with port 0 in tests).
pub async fn serve(
    addr: &str,
    app: Router,
) -> anyhow::Result<(std::net::SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    let h = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("server error");
    });
    Ok((local, h))
}
