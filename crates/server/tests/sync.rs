//! End-to-end sync tests: real server, real WebSockets, and the same
//! `Board` client logic the browser runs (compiled natively here).

use futures::{SinkExt, StreamExt};
use proofboard_server::{router, serve, store::Store};
use proofboard_wasm::Board;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Client {
    board: Board,
    ws: Option<Ws>,
}

impl Client {
    fn new(session: u32) -> Self {
        Client {
            board: Board::new(0xabc, session),
            ws: None,
        }
    }

    async fn connect(&mut self, addr: SocketAddr, room: &str) {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/{room}"))
            .await
            .unwrap();
        ws.send(Message::Binary(self.board.hello("t".into(), 0).into()))
            .await
            .unwrap();
        self.ws = Some(ws);
        self.until(|b| b.is_online()).await;
    }

    fn disconnect(&mut self) {
        self.ws = None;
        self.board.disconnected();
    }

    async fn flush(&mut self) {
        let Some(ws) = self.ws.as_mut() else { return };
        while let Some(b) = self.board.next_outgoing() {
            ws.send(Message::Binary(b.into())).await.unwrap();
        }
    }

    /// Process incoming messages until `cond` holds (or panic after 5 s).
    async fn until(&mut self, cond: impl Fn(&Board) -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            self.flush().await;
            if cond(&self.board) {
                return;
            }
            let ws = self.ws.as_mut().expect("not connected");
            match tokio::time::timeout_at(deadline, ws.next()).await {
                Ok(Some(Ok(Message::Binary(b)))) => {
                    self.board.receive(&b).unwrap();
                }
                Ok(Some(Ok(_))) => {}
                Ok(other) => panic!("connection ended: {other:?}"),
                Err(_) => panic!("timed out; stats {}", self.board.stats_json()),
            }
        }
    }

    async fn synced(&mut self) {
        self.until(|b| b.unsynced() == 0).await;
    }

    fn elements(&self) -> String {
        self.board.elements_json()
    }
}

async fn start(store: Store) -> SocketAddr {
    serve("127.0.0.1:0", router(store, None)).await.unwrap().0
}

#[tokio::test]
async fn edits_reach_other_clients() {
    let addr = start(Store::memory()).await;
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(addr, "r1").await;
    b.connect(addr, "r1").await;

    a.board.add_stroke(
        10.0,
        10.0,
        0xff0000,
        3.0,
        vec![0.0, 0.0, 5.0, 5.0, 9.0, 2.0],
    );
    let t = a.board.add_text(100.0, 50.0, "e^{i\\pi}");
    a.synced().await;
    b.until(|b| b.elements_json().contains("e^{i\\\\pi}")).await;

    // Concurrent edits to the same text box from both sides.
    a.board.edit_text(&t, 8, 0, " + 1 = 0").unwrap();
    b.board.edit_text(&t, 0, 0, "Euler: ").unwrap();
    a.synced().await;
    b.synced().await;
    let want = "Euler: e^{i\\\\pi} + 1 = 0";
    a.until(|x| x.elements_json().contains(want)).await;
    b.until(|x| x.elements_json().contains(want)).await;
    assert_eq!(a.elements(), b.elements());
}

#[tokio::test]
async fn offline_edits_merge_on_reconnect() {
    let addr = start(Store::memory()).await;
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(addr, "r2").await;
    b.connect(addr, "r2").await;
    let t = a.board.add_text(0.0, 0.0, "x");
    a.synced().await;
    b.until(|b| b.elements_json().contains("\"x\"")).await;

    a.disconnect();
    // Both keep working; A is offline.
    a.board.edit_text(&t, 1, 0, "^2").unwrap();
    for i in 0..20 {
        a.board
            .add_stroke(i as f32, 0.0, 0, 1.0, vec![0.0, 0.0, 1.0, 1.0]);
    }
    b.board.edit_text(&t, 0, 0, "f(x) = ").unwrap();
    b.synced().await;
    assert!(a.board.unsynced() > 0);

    a.connect(addr, "r2").await;
    a.synced().await;
    b.until(|b| b.elements_json().matches("stroke").count() == 20)
        .await;
    a.until(|a| a.elements_json().contains("f(x) = x^2")).await;
    assert_eq!(a.elements(), b.elements());
}

#[tokio::test]
async fn late_joiner_gets_history_and_presence() {
    let addr = start(Store::memory()).await;
    let mut a = Client::new(1);
    a.connect(addr, "r3").await;
    for i in 0..50 {
        a.board
            .add_stroke(i as f32, i as f32, 0, 1.0, vec![0.0, 0.0, 2.0, 2.0]);
    }
    a.board.set_presence(true, 5.0, 6.0, 0.0, 0.0, vec![]);
    a.synced().await;
    let mut c = Client::new(3);
    c.connect(addr, "r3").await;
    assert_eq!(c.elements(), a.elements());
    assert!(
        c.board.peers_json().contains("[5.0,6.0]"),
        "{}",
        c.board.peers_json()
    );
}

#[tokio::test]
async fn sqlite_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pb.db");
    let db = db.to_str().unwrap();
    let want;
    {
        let (addr, h) = serve(
            "127.0.0.1:0",
            router(Store::sqlite(db, true).unwrap(), None),
        )
        .await
        .unwrap();
        let mut a = Client::new(1);
        a.connect(addr, "persist").await;
        let t = a.board.add_text(1.0, 2.0, "\\int_0^1 x\\,dx");
        a.board
            .add_stroke(3.0, 4.0, 7, 2.0, vec![0.0, 0.0, 1.5, 1.25]);
        a.board.move_element(&t, 9.0, 9.0).unwrap();
        a.synced().await; // acknowledged = committed
        want = a.elements();
        h.abort();
    }
    let addr = start(Store::sqlite(db, true).unwrap()).await;
    let mut b = Client::new(2);
    b.connect(addr, "persist").await;
    assert_eq!(b.elements(), want);
}

#[tokio::test]
async fn reloaded_client_uploads_old_session_ops() {
    // A tab edits offline, is closed (ops saved to IndexedDB), and a new tab
    // with a new session id loads them and must upload them.
    let addr = start(Store::memory()).await;
    let mut old = Client::new(1);
    old.board.add_text(0.0, 0.0, "offline only");
    let saved = old.board.save();
    let mut fresh = Client::new(2);
    fresh.board.load(&saved).unwrap();
    fresh.connect(addr, "r5").await;
    fresh.synced().await;
    let mut other = Client::new(3);
    other.connect(addr, "r5").await;
    assert!(other.elements().contains("offline only"));
}

#[tokio::test]
async fn garbage_closes_the_connection() {
    let addr = start(Store::memory()).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/bad"))
        .await
        .unwrap();
    ws.send(Message::Binary(vec![0xff, 0xff, 0xff, 0xff].into()))
        .await
        .unwrap();
    let r = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(Ok(m)) = ws.next().await {
            if matches!(m, Message::Close(_)) {
                return;
            }
        }
    })
    .await;
    assert!(r.is_ok(), "server kept a connection that sent garbage");
    let resp = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/bad%20name")).await;
    assert!(resp.is_err(), "invalid room name should be rejected");
}

/// Two servers sharing one Redis: edits through one reach clients of the
/// other. Needs a Redis server; CI provides one via REDIS_URL.
#[tokio::test]
async fn two_servers_share_a_board_through_redis() {
    let Ok(url) = std::env::var("REDIS_URL") else {
        // CI sets PROOFBOARD_REQUIRE_REDIS so this can't silently skip there.
        assert!(
            std::env::var("PROOFBOARD_REQUIRE_REDIS").is_err(),
            "REDIS_URL is required"
        );
        eprintln!("REDIS_URL not set; skipping");
        return;
    };
    let room = format!("redis-{}", std::process::id());
    let s1 = start(Store::redis(&url).await.unwrap()).await;
    let s2 = start(Store::redis(&url).await.unwrap()).await;
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(s1, &room).await;
    b.connect(s2, &room).await;
    let t = a.board.add_text(0.0, 0.0, "across servers");
    a.synced().await;
    b.until(|b| b.elements_json().contains("across servers"))
        .await;
    b.board.edit_text(&t, 0, 0, ">> ").unwrap();
    b.board.set_presence(true, 1.0, 2.0, 0.0, 0.0, vec![]);
    b.synced().await;
    a.until(|a| {
        a.elements_json().contains(">> across servers") && a.peers_json().contains("[1.0,2.0]")
    })
    .await;
    // A third server starting later loads the whole history from the stream.
    let s3 = start(Store::redis(&url).await.unwrap()).await;
    let mut c = Client::new(3);
    c.connect(s3, &room).await;
    assert_eq!(c.elements(), a.elements());
}

async fn start_compacting(store: Store, every: usize) -> SocketAddr {
    serve(
        "127.0.0.1:0",
        proofboard_server::router_with(store, None, every),
    )
    .await
    .unwrap()
    .0
}

fn sqlite_rows(db: &str, table: &str) -> i64 {
    let c = rusqlite::Connection::open(db).unwrap();
    c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn sqlite_compaction_bounds_history_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pb.db");
    let db = db.to_str().unwrap();
    let want;
    {
        let addr = start_compacting(Store::sqlite_with(db, true, true).unwrap(), 50).await;
        let mut a = Client::new(1);
        a.connect(addr, "big").await;
        let t = a.board.add_text(0.0, 0.0, "");
        for i in 0..300 {
            a.board
                .add_stroke(i as f32, 0.0, 0, 1.0, vec![0.0, 0.0, 1.0, 1.0]);
            if i % 3 == 0 {
                a.board.edit_text(&t, i / 3, 0, "x").unwrap();
            }
            a.flush().await;
        }
        a.synced().await;
        want = a.elements();
        // A new client joins through a snapshot and sees everything.
        let mut b = Client::new(2);
        b.connect(addr, "big").await;
        assert_eq!(b.elements(), want);
    }
    let ops_rows = sqlite_rows(db, "ops");
    assert!(
        ops_rows < 50,
        "history not compacted: {ops_rows} op rows left"
    );
    assert_eq!(sqlite_rows(db, "snapshots"), 1);
    let free: i64 = rusqlite::Connection::open(db)
        .unwrap()
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap();
    assert_eq!(free, 0, "compaction left free pages (vacuum not running)");
    // Restart: snapshot + remaining ops rebuild the same board.
    let addr = start(Store::sqlite(db, true).unwrap()).await;
    let mut c = Client::new(3);
    c.connect(addr, "big").await;
    assert_eq!(c.elements(), want);
}

#[tokio::test]
async fn without_reclaim_compaction_still_deletes_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pb.db");
    let db = db.to_str().unwrap();
    let addr = start_compacting(Store::sqlite_with(db, true, false).unwrap(), 50).await;
    let mut a = Client::new(1);
    a.connect(addr, "noreclaim").await;
    for i in 0..200 {
        a.board
            .add_stroke(i as f32, 0.0, 0, 1.0, vec![0.0, 0.0, 1.0, 1.0]);
        a.flush().await;
    }
    a.synced().await;
    // Acks go out before compaction runs; a join is handled after it.
    let mut b = Client::new(2);
    b.connect(addr, "noreclaim").await;
    assert_eq!(b.elements(), a.elements());
    assert!(sqlite_rows(db, "ops") < 50);
}

#[tokio::test]
async fn offline_client_catches_up_after_compaction() {
    let addr = start_compacting(Store::memory(), 40).await;
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(addr, "gap").await;
    b.connect(addr, "gap").await;
    let t = a.board.add_text(0.0, 0.0, "x");
    a.synced().await;
    b.until(|b| b.elements_json().contains("\"x\"")).await;
    a.disconnect();
    a.board.edit_text(&t, 1, 0, "^2").unwrap(); // offline edit
                                                // B makes enough edits that the server compacts away what A lacks.
    for i in 0..120 {
        b.board
            .add_stroke(i as f32, 1.0, 0, 1.0, vec![0.0, 0.0, 2.0, 2.0]);
        b.flush().await;
    }
    b.board.edit_text(&t, 0, 0, "y = ").unwrap();
    b.synced().await;
    a.connect(addr, "gap").await; // gets a snapshot, rebases, uploads "^2"
    a.synced().await;
    a.until(|a| a.elements_json().contains("y = x^2")).await;
    b.until(|b| b.elements_json().contains("y = x^2")).await;
    assert_eq!(a.elements(), b.elements());
    assert_eq!(a.elements().matches("stroke").count(), 120);
}

#[tokio::test]
async fn redis_compaction_trims_the_stream() {
    let Ok(url) = std::env::var("REDIS_URL") else {
        assert!(
            std::env::var("PROOFBOARD_REQUIRE_REDIS").is_err(),
            "REDIS_URL is required"
        );
        eprintln!("REDIS_URL not set; skipping");
        return;
    };
    let room = format!("redis-compact-{}", std::process::id());
    let s1 = start_compacting(Store::redis(&url).await.unwrap(), 30).await;
    let s2 = start_compacting(Store::redis(&url).await.unwrap(), 30).await;
    let (mut a, mut b) = (Client::new(1), Client::new(2));
    a.connect(s1, &room).await;
    b.connect(s2, &room).await;
    for i in 0..100 {
        a.board
            .add_stroke(i as f32, 0.0, 0, 1.0, vec![0.0, 0.0, 1.0, 1.0]);
        b.board
            .add_stroke(i as f32, 9.0, 0, 1.0, vec![0.0, 0.0, 1.0, 1.0]);
        a.flush().await;
        b.flush().await;
    }
    a.synced().await;
    b.synced().await;
    a.until(|x| x.elements_json().matches("stroke").count() == 200)
        .await;
    b.until(|x| x.elements_json().matches("stroke").count() == 200)
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut c = client.get_multiplexed_async_connection().await.unwrap();
    let len: i64 = redis::cmd("XLEN")
        .arg(format!("pb:ops:{room}"))
        .query_async(&mut c)
        .await
        .unwrap();
    assert!(len < 200, "stream not trimmed: {len} entries");
    // A server starting now loads snapshot + tail and has everything.
    let s3 = start(Store::redis(&url).await.unwrap()).await;
    let mut n = Client::new(3);
    n.connect(s3, &room).await;
    assert_eq!(n.elements(), a.elements());
}

/// Send raw client messages and return the first error the server reports
/// before closing (or None if it never does within a few seconds).
async fn error_after(
    addr: SocketAddr,
    room: &str,
    msgs: Vec<proofboard_core::ClientMsg>,
) -> Option<String> {
    use proofboard_core::{decode, encode, ServerMsg};
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws/{room}"))
        .await
        .unwrap();
    for m in msgs {
        if ws.send(Message::Binary(encode(&m).into())).await.is_err() {
            break;
        }
    }
    let r = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(m)) = ws.next().await {
            if let Message::Binary(b) = m {
                if let Ok(ServerMsg::Error(e)) = decode::<ServerMsg>(&b) {
                    return Some(e);
                }
            }
        }
        None
    })
    .await;
    r.ok().flatten()
}

fn hello(session: u64) -> proofboard_core::ClientMsg {
    proofboard_core::ClientMsg::Hello {
        session,
        vv: Default::default(),
        presence: Default::default(),
    }
}

#[tokio::test]
async fn floods_are_rate_limited() {
    let addr = start(Store::memory()).await;
    let mut d = proofboard_core::Doc::new(77);
    let mut msgs = vec![hello(77)];
    for _ in 0..80 {
        let ops: Vec<_> = (0..1000)
            .map(|i| d.add_stroke(i as f32, 0.0, 0, 1.0, &[0.0, 0.0]))
            .collect();
        msgs.push(proofboard_core::ClientMsg::Ops(ops));
    }
    assert_eq!(
        error_after(addr, "flood", msgs).await.as_deref(),
        Some("rate limit exceeded")
    );
}

#[tokio::test]
async fn oversized_ops_are_rejected() {
    let addr = start(Store::memory()).await;
    let mut d = proofboard_core::Doc::new(78);
    let huge: Vec<f32> = (0..2 * (proofboard_server::MAX_STROKE_POINTS + 1))
        .map(|i| i as f32)
        .collect();
    let op = d.add_stroke(0.0, 0.0, 0, 1.0, &huge);
    let msgs = vec![hello(78), proofboard_core::ClientMsg::Ops(vec![op])];
    assert_eq!(
        error_after(addr, "huge", msgs).await.as_deref(),
        Some("op too large")
    );
}

#[tokio::test]
async fn a_large_offline_upload_is_still_accepted() {
    // 20,000 offline edits arrive in one burst on reconnect: under the burst limit.
    let addr = start(Store::memory()).await;
    let mut a = Client::new(1);
    for i in 0..20_000 {
        a.board.add_stroke(i as f32, 0.0, 0, 1.0, vec![0.0, 0.0]);
    }
    a.connect(addr, "upload").await;
    a.synced().await;
    let mut b = Client::new(2);
    b.connect(addr, "upload").await;
    assert_eq!(b.elements().matches("stroke").count(), 20_000);
}
