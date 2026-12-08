//! Load and micro benchmarks.
//!
//!   proofboard-loadtest sync --rooms 50 --clients 8 --rate 10 --duration 20
//!   proofboard-loadtest crdt
//!
//! `sync` opens rooms x clients WebSockets. Each client draws strokes at
//! `rate` per second; every other client in the room should receive each
//! one. It reports server throughput, fan-out latency (send to receipt by
//! another client) and commit latency (send to the server's Ack).

use clap::{Parser, Subcommand};
use futures::{SinkExt, StreamExt};
use proofboard_core::{decode, encode, ClientMsg, Doc, Presence, ServerMsg, VersionVector};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    Sync {
        #[arg(long, default_value = "ws://127.0.0.1:8080")]
        url: String,
        #[arg(long, default_value_t = 20)]
        rooms: usize,
        #[arg(long, default_value_t = 5)]
        clients: usize,
        /// Strokes per second per client.
        #[arg(long, default_value_t = 10.0)]
        rate: f64,
        #[arg(long, default_value_t = 15)]
        duration: u64,
        /// Points per stroke.
        #[arg(long, default_value_t = 40)]
        points: usize,
        #[arg(long)]
        json: bool,
    },
    Crdt,
    /// Build one big board, then time how long a new user takes to join it.
    Join {
        #[arg(long, default_value = "ws://127.0.0.1:8080")]
        url: String,
        #[arg(long, default_value_t = 30_000)]
        strokes: usize,
        #[arg(long, default_value_t = 100_000)]
        keystrokes: usize,
        #[arg(long, default_value_t = 40_000)]
        moves: usize,
        #[arg(long, default_value_t = 5)]
        joins: usize,
    },
}

async fn connect_ws(
    url: &str,
    room: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    tokio_tungstenite::connect_async(format!("{url}/ws/{room}"))
        .await
        .expect("connect")
        .0
}

async fn join(url: String, strokes: usize, keystrokes: usize, moves: usize, joins: usize) {
    let room = format!(
        "join-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    // Build the board offline in a local replica, then upload it in batches.
    let mut d = Doc::new(77);
    let mut rng = Rng(9);
    let boxes: Vec<_> = (0..50)
        .map(|i| d.add_text(i as f32 * 10.0, 0.0, "")[0].id())
        .collect();
    let mut ids = Vec::new();
    for _ in 0..strokes {
        let pts: Vec<f32> = (0..80).map(|_| rng.f() / 10.0).collect();
        ids.push(d.add_stroke(rng.f(), rng.f(), 0, 2.0, &pts).id());
    }
    for i in 0..keystrokes {
        let b = boxes[i % boxes.len()];
        let len = d.element(b).unwrap().text().unwrap().chars().count();
        if i % 10 == 9 && len > 0 {
            d.edit_text(b, len - 1, 1, "");
        } else {
            d.edit_text(b, len, 0, "x");
        }
    }
    for _ in 0..moves {
        let id = ids[(rng.next() as usize) % ids.len()];
        d.move_element(id, rng.f(), rng.f());
    }
    let total = d.log().len();
    let mut ws = connect_ws(&url, &room).await;
    let hello = ClientMsg::Hello {
        session: 77,
        vv: VersionVector::default(),
        presence: Presence::default(),
    };
    ws.send(Message::Binary(encode(&hello).into()))
        .await
        .unwrap();
    let _welcome = ws.next().await;
    let t0 = Instant::now();
    for chunk in d.log().chunks(500) {
        ws.send(Message::Binary(
            encode(&ClientMsg::Ops(chunk.to_vec())).into(),
        ))
        .await
        .unwrap();
    }
    let want = d.version().get(77);
    while let Some(Ok(Message::Binary(b))) = ws.next().await {
        if let Ok(ServerMsg::Ack(vv)) = decode::<ServerMsg>(&b) {
            if vv.get(77) >= want {
                break;
            }
        }
    }
    let upload_s = t0.elapsed().as_secs_f64();
    tokio::time::sleep(Duration::from_millis(500)).await; // let any compaction finish
                                                          // Joins: a fresh client with nothing, until its replica matches.
    let mut times = Vec::new();
    let mut bytes = 0usize;
    let mut via_snapshot = false;
    for j in 0..joins {
        let t = Instant::now();
        let mut ws = connect_ws(&url, &room).await;
        let hello = ClientMsg::Hello {
            session: 1000 + j as u64,
            vv: VersionVector::default(),
            presence: Presence::default(),
        };
        ws.send(Message::Binary(encode(&hello).into()))
            .await
            .unwrap();
        let Some(Ok(Message::Binary(b))) = ws.next().await else {
            panic!("no welcome")
        };
        bytes = b.len();
        let mut c = Doc::new(1000 + j as u64);
        match decode::<ServerMsg>(&b).unwrap() {
            ServerMsg::Welcome { snapshot, ops, .. } => {
                via_snapshot = snapshot.is_some();
                if let Some(s) = snapshot {
                    c.rebase(s);
                }
                c.apply(ops);
            }
            _ => panic!("expected welcome"),
        }
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(c.fingerprint(), d.fingerprint(), "joiner state differs");
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!(
        "{}",
        serde_json::json!({
            "ops": total, "upload_ops_per_sec": (total as f64 / upload_s).round(),
            "join_median_ms": (times[times.len() / 2] * 10.0).round() / 10.0,
            "welcome_bytes": bytes, "via_snapshot": via_snapshot,
        })
    );
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f32 {
        (self.next() % 10_000) as f32 / 10.0
    }
}

#[derive(Default)]
struct Shared {
    sent: Mutex<HashMap<(u64, u64), Instant>>,
    fanout: Mutex<Vec<u32>>, // microseconds
    commit: Mutex<Vec<u32>>,
    strokes_sent: AtomicU64,
    deliveries: AtomicU64,
    errors: AtomicU64,
    connected: AtomicU64,
}

fn pct(v: &mut [u32], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p) as usize] as f64 / 1000.0
}

async fn client(
    url: String,
    room: String,
    replica: u64,
    rate: f64,
    points: usize,
    until: Instant,
    sh: Arc<Shared>,
) {
    // Retry with backoff: a burst of connects can overflow the listen backlog.
    let mut ws = None;
    for attempt in 0..6 {
        match tokio_tungstenite::connect_async(format!("{url}/ws/{room}")).await {
            Ok((w, _)) => {
                ws = Some(w);
                break;
            }
            Err(e) => {
                if attempt == 5 {
                    eprintln!("connect failed: {e}");
                }
                tokio::time::sleep(Duration::from_millis(50 << attempt)).await;
            }
        }
    }
    let Some(ws) = ws else {
        sh.errors.fetch_add(1, Relaxed);
        return;
    };
    sh.connected.fetch_add(1, Relaxed);
    let (mut tx, mut rx) = ws.split();
    let mut doc = Doc::new(replica);
    let hello = ClientMsg::Hello {
        session: replica,
        vv: VersionVector::default(),
        presence: Presence {
            name: format!("bot{replica}"),
            ..Default::default()
        },
    };
    if tx
        .send(Message::Binary(encode(&hello).into()))
        .await
        .is_err()
    {
        sh.errors.fetch_add(1, Relaxed);
        return;
    }
    // Receive loop: record when other clients' strokes arrive.
    let sh2 = sh.clone();
    let reader = tokio::spawn(async move {
        let mut my_pending: Vec<(u64, Instant)> = Vec::new();
        let _ = &mut my_pending;
        while let Some(Ok(m)) = rx.next().await {
            let Message::Binary(b) = m else { continue };
            match decode::<ServerMsg>(&b) {
                Ok(ServerMsg::Ops(ops)) => {
                    let now = Instant::now();
                    let sent = sh2.sent.lock().unwrap();
                    let mut lat = Vec::with_capacity(ops.len());
                    for o in &ops {
                        if let Some(t) = sent.get(&(o.replica, o.seq)) {
                            lat.push(now.duration_since(*t).as_micros() as u32);
                        }
                    }
                    drop(sent);
                    sh2.deliveries.fetch_add(lat.len() as u64, Relaxed);
                    sh2.fanout.lock().unwrap().extend(lat);
                }
                Ok(ServerMsg::Ack(vv)) => {
                    let now = Instant::now();
                    let upto = vv.get(replica);
                    let sent = sh2.sent.lock().unwrap();
                    // Ack covers every seq up to `upto`; time the newest one.
                    if let Some(t) = sent.get(&(replica, upto)) {
                        let l = now.duration_since(*t).as_micros() as u32;
                        drop(sent);
                        sh2.commit.lock().unwrap().push(l);
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    sh2.errors.fetch_add(1, Relaxed);
                }
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await; // let everyone join
    let mut rng = Rng(replica | 1);
    let period = Duration::from_secs_f64(1.0 / rate);
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while Instant::now() < until {
        tick.tick().await;
        let pts: Vec<f32> = (0..points * 2)
            .scan(0.0f32, |acc, _| {
                *acc += rng.f() / 100.0;
                Some(*acc)
            })
            .collect();
        let op = doc.add_stroke(rng.f(), rng.f(), 0x1f2933, 2.0, &pts);
        sh.sent
            .lock()
            .unwrap()
            .insert((op.replica, op.seq), Instant::now());
        if let Err(e) = tx
            .send(Message::Binary(encode(&ClientMsg::Ops(vec![op])).into()))
            .await
        {
            eprintln!("send failed: {e}");
            sh.errors.fetch_add(1, Relaxed);
            break;
        }
        sh.strokes_sent.fetch_add(1, Relaxed);
    }
    tokio::time::sleep(Duration::from_millis(1500)).await; // drain
    let _ = tx.close().await;
    reader.abort();
}

async fn sync(
    url: String,
    rooms: usize,
    clients: usize,
    rate: f64,
    duration: u64,
    points: usize,
    json: bool,
) {
    let sh = Arc::new(Shared::default());
    let run = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let until = Instant::now() + Duration::from_secs(duration);
    let start = Instant::now();
    let mut hs = Vec::new();
    for r in 0..rooms {
        for c in 0..clients {
            let replica = ((r as u64) << 20) | (c as u64 + 1) | 1 << 40;
            hs.push(tokio::spawn(client(
                url.clone(),
                format!("load-{run}-{r}"),
                replica,
                rate,
                points,
                until,
                sh.clone(),
            )));
            tokio::time::sleep(Duration::from_micros(500)).await; // ramp up
        }
    }
    for h in hs {
        let _ = h.await;
    }
    let secs = duration as f64;
    let _ = start;
    let sent = sh.strokes_sent.load(Relaxed);
    let delivered = sh.deliveries.load(Relaxed);
    let expected = sent * (clients as u64 - 1);
    let mut f = sh.fanout.lock().unwrap();
    let mut c = sh.commit.lock().unwrap();
    let out = serde_json::json!({
        "connections": rooms * clients,
        "rooms": rooms,
        "clients_per_room": clients,
        "points_per_stroke": points,
        "strokes_per_sec": sent as f64 / secs,
        "deliveries_per_sec": delivered as f64 / secs,
        "delivered_fraction": if expected == 0 { 1.0 } else { delivered as f64 / expected as f64 },
        "fanout_p50_ms": pct(&mut f, 0.5),
        "fanout_p99_ms": pct(&mut f, 0.99),
        "commit_p50_ms": pct(&mut c, 0.5),
        "commit_p99_ms": pct(&mut c, 0.99),
        "connected": sh.connected.load(Relaxed),
        "errors": sh.errors.load(Relaxed),
    });
    if json {
        println!("{out}");
    } else {
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    }
}

fn crdt() {
    // 1. Typing: one character per op into one text box.
    let mut d = Doc::new(1);
    let t = d.add_text(0.0, 0.0, "")[0].id();
    let n = 100_000;
    let t0 = Instant::now();
    for i in 0..n {
        d.edit_text(t, i, 0, "x");
    }
    let typing = n as f64 / t0.elapsed().as_secs_f64();

    // 2. Applying a remote replica's typing (what a joining client does).
    let ops = d.log().to_vec();
    let t0 = Instant::now();
    let mut e = Doc::new(2);
    e.apply(ops.clone());
    let replay = ops.len() as f64 / t0.elapsed().as_secs_f64();
    assert_eq!(e.fingerprint(), d.fingerprint());

    // 3. Merge after a long offline split: two replicas, 20k edits each.
    let mut a = Doc::new(10);
    let base = a.add_text(0.0, 0.0, "shared")[0].id();
    let mut b = Doc::new(11);
    b.apply(a.log().to_vec());
    let mut rng = Rng(42);
    for _ in 0..20_000 {
        for doc in [&mut a, &mut b] {
            if rng.next().is_multiple_of(4) {
                let pts: Vec<f32> = (0..20).map(|_| rng.f()).collect();
                doc.add_stroke(rng.f(), rng.f(), 0, 2.0, &pts);
            } else {
                let len = doc.element(base).unwrap().text().unwrap().chars().count();
                let at = (rng.next() as usize) % (len + 1);
                doc.edit_text(base, at, 0, "y");
            }
        }
    }
    let (la, lb) = (a.log().to_vec(), b.log().to_vec());
    let t0 = Instant::now();
    a.apply(lb);
    b.apply(la);
    let merge_ms = t0.elapsed().as_secs_f64() * 1000.0 / 2.0;
    assert_eq!(a.fingerprint(), b.fingerprint());

    // 4. Wire size of a 200-point stroke: binary vs JSON.
    let mut s = Doc::new(3);
    let mut x = 0.0f32;
    let pts: Vec<f32> = (0..400)
        .map(|i| {
            x += if i % 2 == 0 { 1.7 } else { 0.9 };
            x
        })
        .collect();
    let op = s.add_stroke(100.0, 100.0, 0x2f80ed, 3.0, &pts);
    let bin = encode(&op).len();
    let json_floats = serde_json::json!({ "replica": op.replica, "seq": op.seq, "lamport": op.lamport,
        "kind": { "Stroke": { "x": 100.0, "y": 100.0, "color": 0x2f80ed, "width": 3.0, "pts": pts } } }).to_string().len();

    let out = serde_json::json!({
        "typing_ops_per_sec": typing.round(),
        "replay_ops_per_sec": replay.round(),
        "offline_merge_20k_each_ms": (merge_ms * 10.0).round() / 10.0,
        "stroke_200pts_binary_bytes": bin,
        "stroke_200pts_json_bytes": json_floats,
        "size_ratio": (json_floats as f64 / bin as f64 * 10.0).round() / 10.0,
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

#[tokio::main]
async fn main() {
    match Cli::parse().cmd {
        Cmd::Sync {
            url,
            rooms,
            clients,
            rate,
            duration,
            points,
            json,
        } => sync(url, rooms, clients, rate, duration, points, json).await,
        Cmd::Crdt => crdt(),
        Cmd::Join {
            url,
            strokes,
            keystrokes,
            moves,
            joins,
        } => join(url, strokes, keystrokes, moves, joins).await,
    }
}
