//! One actor task per board. It owns the board's CRDT replica and its
//! connections, so there are no locks on the hot path: every message for a
//! room is handled in order by that room's task.

use crate::store::{Remote, Store};
use crate::Metrics;
use axum::body::Bytes;
use proofboard_core::{encode, ClientMsg, Doc, Op, Presence, ServerMsg, VersionVector};
use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// Messages a connection's outgoing queue may hold before it counts as too
/// slow and is dropped, so one bad network can't stall a room.
pub const CONN_QUEUE: usize = 512;
const IDLE_UNLOAD: Duration = Duration::from_secs(60);

pub type ConnTx = mpsc::Sender<Bytes>;

pub enum RoomMsg {
    Join { conn: u64, tx: ConnTx },
    Client { conn: u64, msg: ClientMsg },
    Leave { conn: u64 },
    Stats(oneshot::Sender<RoomStats>),
}

#[derive(serde::Serialize, Debug, Clone)]
pub struct RoomStats {
    pub room: String,
    pub ops: usize,
    pub elements: usize,
    pub connections: usize,
}

struct Conn {
    tx: ConnTx,
    session: Option<u64>,
    presence: Presence,
}

pub struct Rooms {
    pub store: Arc<Store>,
    pub metrics: Arc<Metrics>,
    /// Snapshot a board and drop its op history after this many ops (0 = never).
    pub compact_every: usize,
    map: Mutex<HashMap<String, mpsc::UnboundedSender<RoomMsg>>>,
}

/// A joining client missing more ops than this gets a snapshot instead:
/// loading state is much faster than replaying history.
const SNAPSHOT_IF_MISSING: usize = 2_000;

impl Rooms {
    pub fn new(store: Arc<Store>, metrics: Arc<Metrics>, compact_every: usize) -> Arc<Self> {
        Arc::new(Rooms {
            store,
            metrics,
            compact_every,
            map: Mutex::new(HashMap::new()),
        })
    }

    /// Send to a room, starting its actor if it isn't loaded. Sending under
    /// the map lock is what makes idle unloading race-free (see `run`).
    pub fn send(self: &Arc<Self>, room: &str, msg: RoomMsg) {
        let mut map = self.map.lock().unwrap();
        let tx = map.entry(room.to_string()).or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            self.metrics.rooms.fetch_add(1, Relaxed);
            tokio::spawn(run(self.clone(), room.to_string(), rx));
            tx
        });
        if let Err(mpsc::error::SendError(msg)) = tx.send(msg) {
            // The actor died (e.g. storage failed on load). Start a fresh one.
            map.remove(room);
            drop(map);
            self.send(room, msg);
        }
    }

    pub fn loaded(&self) -> usize {
        self.map.lock().unwrap().len()
    }
}

struct Room {
    name: String,
    doc: Doc,
    conns: HashMap<u64, Conn>,
    rooms: Arc<Rooms>,
    /// Last Redis stream entry applied (Redis mode).
    cursor: String,
}

impl Room {
    fn send_to(&mut self, conn: u64, msg: &ServerMsg) {
        let bytes = Bytes::from(encode(msg));
        self.push(conn, bytes);
    }

    fn push(&mut self, conn: u64, bytes: Bytes) {
        let Some(c) = self.conns.get(&conn) else {
            return;
        };
        self.rooms
            .metrics
            .bytes_out
            .fetch_add(bytes.len() as u64, Relaxed);
        match c.tx.try_send(bytes) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Too slow. Dropping the sender closes its socket; the client
                // reconnects and catches up through Hello/Welcome.
                self.rooms.metrics.slow_drops.fetch_add(1, Relaxed);
                self.leave(conn);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => self.leave(conn),
        }
    }

    /// Send to every greeted connection except `skip`.
    fn broadcast(&mut self, msg: &ServerMsg, skip: Option<u64>) {
        let bytes = Bytes::from(encode(msg));
        let targets: Vec<u64> = self
            .conns
            .iter()
            .filter(|(id, c)| Some(**id) != skip && c.session.is_some())
            .map(|(id, _)| *id)
            .collect();
        for id in targets {
            self.push(id, bytes.clone());
        }
    }

    fn leave(&mut self, conn: u64) {
        if let Some(c) = self.conns.remove(&conn) {
            self.rooms.metrics.connections.fetch_sub(1, Relaxed);
            if let Some(session) = c.session {
                self.broadcast(&ServerMsg::Left { session }, None);
            }
        }
    }

    fn hello(&mut self, conn: u64, session: u64, vv: VersionVector, presence: Presence) {
        let peers = self
            .conns
            .values()
            .filter_map(|c| c.session.map(|s| (s, c.presence.clone())))
            .collect();
        let m = &self.rooms.metrics;
        let welcome = match self.doc.ops_since(&vv) {
            // compact_every = 0 keeps the original behavior: always replay history.
            Some(ops) if ops.len() <= SNAPSHOT_IF_MISSING || self.rooms.compact_every == 0 => {
                m.ops_out.fetch_add(ops.len() as u64, Relaxed);
                ServerMsg::Welcome {
                    vv: self.doc.version().clone(),
                    snapshot: None,
                    ops,
                    peers,
                }
            }
            // Far behind, or what it lacks was compacted away.
            _ => {
                m.snapshot_welcomes.fetch_add(1, Relaxed);
                ServerMsg::Welcome {
                    vv: self.doc.version().clone(),
                    snapshot: Some(self.doc.snapshot()),
                    ops: vec![],
                    peers,
                }
            }
        };
        if let Some(c) = self.conns.get_mut(&conn) {
            c.session = Some(session);
            c.presence = presence.clone();
        }
        self.send_to(conn, &welcome);
        self.broadcast(&ServerMsg::Presence { session, presence }, Some(conn));
    }

    async fn presence(&mut self, conn: u64, presence: Presence) {
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        let Some(session) = c.session else { return };
        c.presence = presence.clone();
        let msg = ServerMsg::Presence { session, presence };
        self.broadcast(&msg, Some(conn));
        self.rooms.store.publish_presence(&self.name, &msg).await;
    }

    /// Apply client ops, commit them, then fan out. `batch` holds every
    /// Ops message that was queued, so one commit covers all of them.
    async fn ops(&mut self, batch: Vec<(u64, Vec<Op>)>) -> bool {
        let m = self.rooms.metrics.clone();
        let mut applied = Vec::new();
        let mut senders = Vec::new();
        for (conn, ops) in batch {
            m.ops_in.fetch_add(ops.len() as u64, Relaxed);
            let new = self.doc.apply(ops);
            if !new.is_empty() {
                applied.push((conn, new));
            }
            senders.push(conn);
        }
        let all: Vec<Op> = applied
            .iter()
            .flat_map(|(_, o)| o.iter().cloned())
            .collect();
        if !all.is_empty() {
            let t = Instant::now();
            if let Err(e) = self.rooms.store.append(&self.name, &all).await {
                // Never acknowledge what isn't stored. Clients keep their
                // ops and resend them after reconnecting.
                tracing::error!(room = %self.name, "commit failed: {e:#}");
                let ids: Vec<u64> = self.conns.keys().copied().collect();
                for id in ids {
                    self.send_to(id, &ServerMsg::Error("storage unavailable".into()));
                    self.leave(id);
                }
                return false; // the actor exits; the next join reloads from storage
            }
            m.commits.fetch_add(1, Relaxed);
            m.commit_micros
                .fetch_add(t.elapsed().as_micros() as u64, Relaxed);
            m.ops_applied.fetch_add(all.len() as u64, Relaxed);
            for (conn, ops) in applied {
                m.ops_out.fetch_add(
                    (ops.len() * self.conns.len().saturating_sub(1)) as u64,
                    Relaxed,
                );
                self.broadcast(&ServerMsg::Ops(ops), Some(conn));
            }
        }
        let ack = ServerMsg::Ack(self.doc.version().clone());
        senders.sort_unstable();
        senders.dedup();
        for conn in senders {
            self.send_to(conn, &ack);
        }
        self.maybe_compact().await
    }

    /// Once the history is long, store a snapshot and drop the ops it
    /// covers, both on disk and in memory. Only committed state is in the
    /// doc at this point (ops are applied, then committed, before we get
    /// here), and nothing may be waiting on missing dependencies.
    async fn maybe_compact(&mut self) -> bool {
        let every = self.rooms.compact_every;
        if every == 0 || self.doc.log().len() < every || self.doc.pending_len() > 0 {
            return true;
        }
        let t = Instant::now();
        let snap = self.doc.snapshot();
        if let Err(e) = self
            .rooms
            .store
            .save_snapshot(&self.name, &snap, &self.cursor)
            .await
        {
            // Keep the history; a later attempt may succeed.
            tracing::warn!(room = %self.name, "snapshot failed: {e:#}");
            return true;
        }
        let ops = self.doc.log().len();
        self.doc.compact();
        self.rooms.metrics.snapshots.fetch_add(1, Relaxed);
        tracing::info!(room = %self.name, ops, elements = snap.elements.len(), ms = t.elapsed().as_millis() as u64, "compacted");
        true
    }
}

async fn run(rooms: Arc<Rooms>, name: String, mut rx: mpsc::UnboundedReceiver<RoomMsg>) {
    let loaded = match rooms.store.load(&name).await {
        Ok(v) => v,
        Err(e) => {
            tracing::error!(room = %name, "load failed: {e:#}");
            rooms.map.lock().unwrap().remove(&name);
            rooms.metrics.rooms.fetch_sub(1, Relaxed);
            return;
        }
    };
    let mut doc = match loaded.snapshot {
        Some(snap) => Doc::from_snapshot(0, snap, vec![]),
        None => Doc::new(0),
    };
    doc.apply(loaded.ops);
    let mut remote = rooms.store.tail(&name, loaded.cursor.clone());
    let mut room = Room {
        name: name.clone(),
        doc,
        conns: HashMap::new(),
        rooms: rooms.clone(),
        cursor: loaded.cursor,
    };
    tracing::info!(room = %name, ops = room.doc.log().len(), "room loaded");

    // A message pulled out of the queue while batching, handled next.
    let mut stash: Option<RoomMsg> = None;
    loop {
        let msg = if let Some(m) = stash.take() {
            m
        } else {
            tokio::select! {
                m = rx.recv() => match m { Some(m) => m, None => break },
                r = async { match remote.as_mut() { Some(t) => t.recv().await, None => std::future::pending().await } } => {
                    match r {
                        Some(Remote::Ops(ops, cursor)) => {
                            let new = room.doc.apply(ops);
                            room.cursor = cursor;
                            if !new.is_empty() {
                                room.broadcast(&ServerMsg::Ops(new), None);
                            }
                            room.maybe_compact().await;
                        }
                        Some(Remote::Presence(msg)) => room.broadcast(&msg, None),
                        None => remote = None,
                    }
                    continue;
                }
                _ = tokio::time::sleep(IDLE_UNLOAD), if room.conns.is_empty() => {
                    // Unload only if nothing arrived: senders hold the map
                    // lock, so checking emptiness under it closes the race.
                    let mut map = rooms.map.lock().unwrap();
                    if rx.is_empty() {
                        map.remove(&name);
                        rooms.metrics.rooms.fetch_sub(1, Relaxed);
                        tracing::info!(room = %name, "room unloaded");
                        return;
                    }
                    continue;
                }
            }
        };
        match msg {
            RoomMsg::Join { conn, tx } => {
                rooms.metrics.connections.fetch_add(1, Relaxed);
                room.conns.insert(
                    conn,
                    Conn {
                        tx,
                        session: None,
                        presence: Presence::default(),
                    },
                );
            }
            RoomMsg::Leave { conn } => room.leave(conn),
            RoomMsg::Stats(reply) => {
                let _ = reply.send(RoomStats {
                    room: name.clone(),
                    ops: room.doc.log().len(),
                    elements: room.doc.elements().count(),
                    connections: room.conns.len(),
                });
            }
            RoomMsg::Client {
                conn,
                msg:
                    ClientMsg::Hello {
                        session,
                        vv,
                        presence,
                    },
            } => room.hello(conn, session, vv, presence),
            RoomMsg::Client {
                conn,
                msg: ClientMsg::Presence(p),
            } => room.presence(conn, p).await,
            RoomMsg::Client {
                conn,
                msg: ClientMsg::Ops(ops),
            } => {
                // Group commit: gather every Ops message already queued.
                let mut batch = vec![(conn, ops)];
                while let Ok(next) = rx.try_recv() {
                    match next {
                        RoomMsg::Client {
                            conn,
                            msg: ClientMsg::Ops(ops),
                        } => batch.push((conn, ops)),
                        other => {
                            stash = Some(other);
                            break;
                        }
                    }
                }
                if !room.ops(batch).await {
                    rooms.map.lock().unwrap().remove(&name);
                    rooms.metrics.rooms.fetch_sub(1, Relaxed);
                    return;
                }
            }
        }
    }
}
