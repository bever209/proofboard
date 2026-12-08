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
use proofboard_core::{decode, encode, Op, ServerMsg, Snapshot};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// SQLite transactions committed (each is one fsync, covering many appends).
pub static SQLITE_TXNS: AtomicU64 = AtomicU64::new(0);
use tokio::sync::{mpsc, oneshot};

/// In-memory rooms: (encoded snapshot, ops after it).
type MemRooms = Mutex<HashMap<String, (Option<Vec<u8>>, Vec<Op>)>>;

pub enum Store {
    Memory(MemRooms),
    Sqlite(SqliteStore),
    Redis(RedisStore),
}

/// Messages from other servers (Redis mode only).
pub enum Remote {
    /// Ops and the stream id of the last one.
    Ops(Vec<Op>, String),
    Presence(ServerMsg),
}

impl Store {
    pub fn memory() -> Self {
        Store::Memory(Mutex::new(HashMap::new()))
    }

    pub fn sqlite(path: &str, durable: bool) -> Result<Self> {
        Self::sqlite_with(path, durable, false)
    }

    /// `reclaim`: shrink the file after compaction (incremental vacuum).
    /// Costs about 15 ms of p99 commit latency under heavy load, because
    /// SQLite then maintains extra pointer-map pages on every write; without
    /// it, freed pages are reused and the file stays at its high-water mark.
    pub fn sqlite_with(path: &str, durable: bool, reclaim: bool) -> Result<Self> {
        Ok(Store::Sqlite(SqliteStore::open(path, durable, reclaim)?))
    }

    pub async fn redis(url: &str) -> Result<Self> {
        Ok(Store::Redis(RedisStore::connect(url).await?))
    }

    /// A room's latest snapshot (if any), the ops after it, and a cursor
    /// to tail from.
    pub async fn load(&self, room: &str) -> Result<Loaded> {
        match self {
            Store::Memory(m) => {
                let (snap, ops) = m.lock().unwrap().get(room).cloned().unwrap_or_default();
                Ok(Loaded {
                    snapshot: snap.map(|b| decode(&b)).transpose()?,
                    ops,
                    cursor: String::new(),
                })
            }
            Store::Sqlite(s) => s.load(room).await,
            Store::Redis(r) => r.load(room).await,
        }
    }

    /// Durably store a snapshot covering every op appended so far for this
    /// room (`cursor`: the last stream entry it covers, Redis only) and
    /// delete those ops. Callers only snapshot state that is committed.
    pub async fn save_snapshot(&self, room: &str, snap: &Snapshot, cursor: &str) -> Result<()> {
        let bytes = encode(snap);
        match self {
            Store::Memory(m) => {
                m.lock()
                    .unwrap()
                    .insert(room.to_string(), (Some(bytes), Vec::new()));
                Ok(())
            }
            Store::Sqlite(s) => s.save_snapshot(room, bytes).await,
            Store::Redis(r) => r.save_snapshot(room, bytes, cursor).await,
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
                    .1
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

pub struct Loaded {
    pub snapshot: Option<Snapshot>,
    pub ops: Vec<Op>,
    pub cursor: String,
}

// ---------------------------------------------------------------- SQLite

enum SqlReq {
    Load(String, oneshot::Sender<Result<Loaded>>),
    Append(String, Vec<Vec<u8>>, oneshot::Sender<Result<()>>),
    Snapshot(String, Vec<u8>, oneshot::Sender<Result<()>>),
}

pub struct SqliteStore {
    tx: std::sync::mpsc::Sender<SqlReq>,
}

impl SqliteStore {
    fn open(path: &str, durable: bool, reclaim: bool) -> Result<Self> {
        let conn = rusqlite::Connection::open(path).with_context(|| format!("open {path}"))?;
        conn.execute_batch(&format!(
            "PRAGMA auto_vacuum={}; PRAGMA journal_mode=WAL; PRAGMA journal_size_limit=67108864;
             PRAGMA synchronous={}; PRAGMA fullfsync={};
             CREATE TABLE IF NOT EXISTS ops (n INTEGER PRIMARY KEY AUTOINCREMENT, room TEXT NOT NULL, data BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS ops_room ON ops(room, n);
             CREATE TABLE IF NOT EXISTS snapshots (room TEXT PRIMARY KEY, data BLOB NOT NULL);",
            // Only takes effect on a new database file.
            if reclaim { "INCREMENTAL" } else { "NONE" },
            if durable { "FULL" } else { "OFF" },
            // On macOS plain fsync can leave writes in the drive cache;
            // F_FULLFSYNC forces them to stable storage. Ignored elsewhere.
            if durable { "ON" } else { "OFF" }
        ))?;
        let (tx, rx) = std::sync::mpsc::channel::<SqlReq>();
        std::thread::Builder::new()
            .name("sqlite-writer".into())
            .spawn(move || writer(conn, rx, reclaim))?;
        Ok(SqliteStore { tx })
    }

    async fn load(&self, room: &str) -> Result<Loaded> {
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

    async fn save_snapshot(&self, room: &str, bytes: Vec<u8>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(SqlReq::Snapshot(room.to_string(), bytes, tx))
            .context("sqlite writer gone")?;
        rx.await?
    }
}

fn writer(mut conn: rusqlite::Connection, rx: std::sync::mpsc::Receiver<SqlReq>, reclaim: bool) {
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
                // In arrival order: a room's snapshot request always comes
                // after the appends it covers (its actor waited for them).
                let mut ins = txn.prepare_cached("INSERT INTO ops (room, data) VALUES (?1, ?2)")?;
                let mut snap = txn.prepare_cached(
                    "INSERT OR REPLACE INTO snapshots (room, data) VALUES (?1, ?2)",
                )?;
                let mut del = txn.prepare_cached("DELETE FROM ops WHERE room = ?1")?;
                for req in &batch {
                    match req {
                        SqlReq::Append(room, rows, _) => {
                            for r in rows {
                                ins.execute(rusqlite::params![room, r])?;
                            }
                        }
                        SqlReq::Snapshot(room, data, _) => {
                            snap.execute(rusqlite::params![room, data])?;
                            del.execute([room])?;
                        }
                        SqlReq::Load(..) => {}
                    }
                }
            }
            txn.commit()?;
            SQLITE_TXNS.fetch_add(1, Relaxed);
            Ok(())
        })();
        if reclaim && result.is_ok() && batch.iter().any(|r| matches!(r, SqlReq::Snapshot(..))) {
            // Give the space compaction freed back to the file system. The
            // pragma frees pages as its result rows are stepped, so step them
            // all. A failure here costs disk space, never correctness.
            if let Err(e) = vacuum(&conn) {
                tracing::warn!("incremental vacuum: {e}");
            }
        }
        for req in batch {
            match req {
                SqlReq::Append(_, _, ack) | SqlReq::Snapshot(_, _, ack) => acks.push(ack),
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

fn vacuum(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let mut st = conn.prepare("PRAGMA incremental_vacuum")?;
    let mut rows = st.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

fn load_room(conn: &rusqlite::Connection, room: &str) -> Result<Loaded> {
    use rusqlite::OptionalExtension;
    let snapshot = conn
        .prepare_cached("SELECT data FROM snapshots WHERE room = ?1")?
        .query_row([room], |r| r.get::<_, Vec<u8>>(0))
        .optional()?
        .map(|b| decode::<Snapshot>(&b).context("corrupt snapshot"))
        .transpose()?;
    let mut q = conn.prepare_cached("SELECT data FROM ops WHERE room = ?1 ORDER BY n")?;
    let rows = q.query_map([room], |r| r.get::<_, Vec<u8>>(0))?;
    let mut ops = Vec::new();
    for r in rows {
        ops.push(decode(&r?).context("corrupt op row")?);
    }
    Ok(Loaded {
        snapshot,
        ops,
        cursor: String::new(),
    })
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
fn snapshot_key(room: &str) -> String {
    format!("pb:snap:{room}")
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

    async fn load(&self, room: &str) -> Result<Loaded> {
        let mut c = self.conn.clone();
        let (data, snap_cursor): (Option<Vec<u8>>, Option<String>) = redis::cmd("HMGET")
            .arg(snapshot_key(room))
            .arg("data")
            .arg("cursor")
            .query_async(&mut c)
            .await?;
        let snapshot = data
            .map(|b| decode::<Snapshot>(&b).context("corrupt snapshot"))
            .transpose()?;
        // Entries after the snapshot's cursor ("(" makes the start exclusive).
        let start = snap_cursor
            .as_ref()
            .map(|c| format!("({c}"))
            .unwrap_or_else(|| "-".into());
        let reply: redis::streams::StreamRangeReply = redis::cmd("XRANGE")
            .arg(stream_key(room))
            .arg(start)
            .arg("+")
            .query_async(&mut c)
            .await?;
        let cursor = reply
            .ids
            .last()
            .map(|e| e.id.clone())
            .or(snap_cursor)
            .unwrap_or_else(|| "0-0".into());
        Ok(Loaded {
            snapshot,
            ops: ops_from_entries(&reply.ids),
            cursor,
        })
    }

    /// Store the snapshot and trim the stream up to `cursor`, atomically and
    /// only if no other server already stored a newer one: a stale snapshot
    /// must never replace a newer one, or the entries trimmed by the newer
    /// one would be lost.
    async fn save_snapshot(&self, room: &str, bytes: Vec<u8>, cursor: &str) -> Result<()> {
        const SCRIPT: &str = r#"
            local function parse(id)
              local ms, sq = string.match(id, "^(%d+)-(%d+)$")
              return tonumber(ms), tonumber(sq)
            end
            local cur = redis.call('HGET', KEYS[1], 'cursor')
            if cur then
              local cm, cs = parse(cur)
              local nm, ns = parse(ARGV[2])
              if cm > nm or (cm == nm and cs >= ns) then return 0 end
            end
            redis.call('HSET', KEYS[1], 'data', ARGV[1], 'cursor', ARGV[2])
            redis.call('XTRIM', KEYS[2], 'MINID', ARGV[2])
            return 1
        "#;
        if cursor.is_empty() || cursor == "0-0" {
            return Ok(()); // nothing read from the stream yet: nothing to cover
        }
        let mut c = self.conn.clone();
        let _: i64 = redis::Script::new(SCRIPT)
            .key(snapshot_key(room))
            .key(stream_key(room))
            .arg(bytes)
            .arg(cursor)
            .invoke_async(&mut c)
            .await?;
        Ok(())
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
                            if !ops.is_empty()
                                && ops_tx.send(Remote::Ops(ops, cursor.clone())).await.is_err()
                            {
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
