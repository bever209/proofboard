//! Where ops live. Three backends behind one type:
//!
//! - `Memory`: tests and demos.
//! - `Sqlite`: one server. A single writer thread batches appends from
//!   every room into one transaction (group commit).
//! - `Redis`: several servers. Each room is a Redis Stream that is both
//!   the durable log and the fan-out channel: every server appends with
//!   XADD and tails with XREAD, so an edit made through one server reaches
//!   users connected to the others. Presence goes over Redis pub/sub.

use anyhow::{Context, Result};
use proofboard_core::{decode, encode, Op, ServerMsg};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// SQLite transactions committed (each is one fsync, covering many appends).
pub static SQLITE_TXNS: AtomicU64 = AtomicU64::new(0);
use tokio::sync::{mpsc, oneshot};

pub enum Store {
    Memory(Mutex<HashMap<String, Vec<Op>>>),
    Sqlite(SqliteStore),
    Redis(RedisStore),
}

/// Messages from other servers (Redis mode only).
pub enum Remote {
    Ops(Vec<Op>),
    Presence(ServerMsg),
}

impl Store {
    pub fn memory() -> Self {
        Store::Memory(Mutex::new(HashMap::new()))
    }

    pub fn sqlite(path: &str, durable: bool) -> Result<Self> {
        Ok(Store::Sqlite(SqliteStore::open(path, durable)?))
    }

    pub async fn redis(url: &str) -> Result<Self> {
        Ok(Store::Redis(RedisStore::connect(url).await?))
    }

    /// All ops for a room, plus a cursor to tail from.
    pub async fn load(&self, room: &str) -> Result<(Vec<Op>, String)> {
        match self {
            Store::Memory(m) => Ok((
                m.lock().unwrap().get(room).cloned().unwrap_or_default(),
                String::new(),
            )),
            Store::Sqlite(s) => Ok((s.load(room).await?, String::new())),
            Store::Redis(r) => r.load(room).await,
        }
    }

    /// Durably store ops. Returns once they are committed.
    pub async fn append(&self, room: &str, ops: &[Op]) -> Result<()> {
        match self {
            Store::Memory(m) => {
                m.lock()
                    .unwrap()
                    .entry(room.to_string())
                    .or_default()
                    .extend_from_slice(ops);
                Ok(())
            }
            Store::Sqlite(s) => s.append(room, ops).await,
            Store::Redis(r) => r.append(room, ops).await,
        }
    }

    /// Ops and presence from other servers, starting after `cursor`.
    pub fn tail(&self, room: &str, cursor: String) -> Option<mpsc::Receiver<Remote>> {
        match self {
            Store::Redis(r) => Some(r.tail(room, cursor)),
            _ => None,
        }
    }

    /// Share a presence message with other servers.
    pub async fn publish_presence(&self, room: &str, msg: &ServerMsg) {
        if let Store::Redis(r) = self {
            r.publish_presence(room, msg).await;
        }
    }
}

// ---------------------------------------------------------------- SQLite

enum SqlReq {
    Load(String, oneshot::Sender<Result<Vec<Op>>>),
    Append(String, Vec<Vec<u8>>, oneshot::Sender<Result<()>>),
}

pub struct SqliteStore {
    tx: std::sync::mpsc::Sender<SqlReq>,
}

impl SqliteStore {
    fn open(path: &str, durable: bool) -> Result<Self> {
        let conn = rusqlite::Connection::open(path).with_context(|| format!("open {path}"))?;
        conn.execute_batch(&format!(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous={}; PRAGMA fullfsync={};
             CREATE TABLE IF NOT EXISTS ops (n INTEGER PRIMARY KEY AUTOINCREMENT, room TEXT NOT NULL, data BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS ops_room ON ops(room, n);",
            if durable { "FULL" } else { "OFF" },
            // On macOS plain fsync can leave writes in the drive cache;
            // F_FULLFSYNC forces them to stable storage. Ignored elsewhere.
            if durable { "ON" } else { "OFF" }
        ))?;
        let (tx, rx) = std::sync::mpsc::channel::<SqlReq>();
        std::thread::Builder::new()
            .name("sqlite-writer".into())
            .spawn(move || writer(conn, rx))?;
        Ok(SqliteStore { tx })
    }

    async fn load(&self, room: &str) -> Result<Vec<Op>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SqlReq::Load(room.to_string(), tx))
            .context("sqlite writer gone")?;
        rx.await?
    }

    async fn append(&self, room: &str, ops: &[Op]) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        let rows = ops.iter().map(encode).collect();
        self.tx
            .send(SqlReq::Append(room.to_string(), rows, tx))
            .context("sqlite writer gone")?;
        rx.await?
    }
}

fn writer(mut conn: rusqlite::Connection, rx: std::sync::mpsc::Receiver<SqlReq>) {
    while let Ok(first) = rx.recv() {
        // Take everything that queued up while the last commit was running
        // and commit it together: one fsync for many rooms' edits.
        let mut batch = vec![first];
        while let Ok(more) = rx.try_recv() {
            batch.push(more);
        }
        let mut acks = Vec::new();
        let result = (|| -> rusqlite::Result<()> {
            let txn = conn.transaction()?;
            {
                let mut ins = txn.prepare_cached("INSERT INTO ops (room, data) VALUES (?1, ?2)")?;
                for req in &batch {
                    if let SqlReq::Append(room, rows, _) = req {
                        for r in rows {
                            ins.execute(rusqlite::params![room, r])?;
                        }
                    }
                }
            }
            txn.commit()?;
            SQLITE_TXNS.fetch_add(1, Relaxed);
            Ok(())
        })();
        for req in batch {
            match req {
                SqlReq::Append(_, _, ack) => acks.push(ack),
                SqlReq::Load(room, reply) => {
                    let _ = reply.send(load_room(&conn, &room));
                }
            }
        }
        for ack in acks {
            let _ = ack.send(
                result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|e| anyhow::anyhow!("sqlite commit: {e}")),
            );
        }
    }
}

fn load_room(conn: &rusqlite::Connection, room: &str) -> Result<Vec<Op>> {
    let mut q = conn.prepare_cached("SELECT data FROM ops WHERE room = ?1 ORDER BY n")?;
    let rows = q.query_map([room], |r| r.get::<_, Vec<u8>>(0))?;
    let mut ops = Vec::new();
    for r in rows {
        ops.push(decode(&r?).context("corrupt op row")?);
    }
    Ok(ops)
}

// ----------------------------------------------------------------- Redis

pub struct RedisStore {
    client: redis::Client,
    conn: redis::aio::MultiplexedConnection,
    /// Tags our own presence messages so we skip them when they come back.
    node: u64,
}

fn stream_key(room: &str) -> String {
    format!("pb:ops:{room}")
}
fn presence_channel(room: &str) -> String {
    format!("pb:presence:{room}")
}

fn ops_from_entries(ids: &[redis::streams::StreamId]) -> Vec<Op> {
    ids.iter()
        .filter_map(|e| match e.map.get("op") {
            Some(redis::Value::BulkString(b)) => decode::<Op>(b).ok(),
            _ => None,
        })
        .collect()
}

impl RedisStore {
    async fn connect(url: &str) -> Result<Self> {
        let client = redis::Client::open(url)?;
        let conn = client
            .get_multiplexed_async_connection()
            .await
            .context("connect to redis")?;
        let node = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos() as u64
            ^ (std::process::id() as u64) << 32;
        Ok(RedisStore { client, conn, node })
    }

    async fn load(&self, room: &str) -> Result<(Vec<Op>, String)> {
        let mut c = self.conn.clone();
        let reply: redis::streams::StreamRangeReply = redis::cmd("XRANGE")
            .arg(stream_key(room))
            .arg("-")
            .arg("+")
            .query_async(&mut c)
            .await?;
        let cursor = reply
            .ids
            .last()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| "0-0".into());
        Ok((ops_from_entries(&reply.ids), cursor))
    }

    async fn append(&self, room: &str, ops: &[Op]) -> Result<()> {
        let mut c = self.conn.clone();
        let mut pipe = redis::pipe();
        for op in ops {
            pipe.cmd("XADD")
                .arg(stream_key(room))
                .arg("*")
                .arg("op")
                .arg(encode(op))
                .ignore();
        }
        let () = pipe.query_async(&mut c).await?;
        Ok(())
    }

    fn tail(&self, room: &str, mut cursor: String) -> mpsc::Receiver<Remote> {
        let (tx, rx) = mpsc::channel(64);
        let client = self.client.clone();
        let key = stream_key(room);
        let chan = presence_channel(room);
        let ops_tx = tx.clone();
        tokio::spawn(async move {
            // A dedicated connection: XREAD BLOCK would stall a shared one.
            let Ok(mut c) = client.get_multiplexed_async_connection().await else {
                return;
            };
            loop {
                let opts = redis::streams::StreamReadOptions::default()
                    .block(2000)
                    .count(1000);
                let r: redis::RedisResult<redis::streams::StreamReadReply> =
                    redis::AsyncCommands::xread_options(&mut c, &[&key], &[&cursor], &opts).await;
                match r {
                    Ok(reply) => {
                        for k in reply.keys {
                            if let Some(last) = k.ids.last() {
                                cursor = last.id.clone();
                            }
                            let ops = ops_from_entries(&k.ids);
                            if !ops.is_empty() && ops_tx.send(Remote::Ops(ops)).await.is_err() {
                                return; // room unloaded
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("redis xread: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    }
                }
                if ops_tx.is_closed() {
                    return;
                }
            }
        });
        let client = self.client.clone();
        let me = self.node;
        tokio::spawn(async move {
            use futures::StreamExt;
            let Ok(mut ps) = client.get_async_pubsub().await else {
                return;
            };
            if ps.subscribe(&chan).await.is_err() {
                return;
            }
            let mut msgs = ps.on_message();
            while let Some(m) = msgs.next().await {
                let Ok((from, msg)) = decode::<(u64, ServerMsg)>(m.get_payload_bytes()) else {
                    continue;
                };
                if from != me && tx.send(Remote::Presence(msg)).await.is_err() {
                    return;
                }
            }
        });
        rx
    }

    async fn publish_presence(&self, room: &str, msg: &ServerMsg) {
        let mut c = self.conn.clone();
        let r: redis::RedisResult<()> = redis::cmd("PUBLISH")
            .arg(presence_channel(room))
            .arg(encode(&(self.node, msg)))
            .query_async(&mut c)
            .await;
        if let Err(e) = r {
            tracing::warn!("redis publish: {e}");
        }
    }
}
