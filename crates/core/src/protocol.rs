//! Messages between browsers and the server, encoded with postcard (a
//! compact binary serde format with varint integers).
//!
//! Sync is anti-entropy by version vector: on connect the client sends
//! what it has, the server answers with everything the client is missing
//! plus its own version vector, and the client uploads everything the
//! server is missing (for example edits made offline). After that, ops
//! stream both ways as they happen.

use crate::doc::{Op, Snapshot};
use crate::ids::VersionVector;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

/// Ephemeral per-user state: never stored, only relayed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    pub name: String,
    pub color: u32,
    pub cursor: Option<(f32, f32)>,
    /// The stroke being drawn right now, as quantized deltas from its first
    /// point (which is `cursor` when drawing started), so others see it live.
    pub drawing: Option<(f32, f32, Vec<i32>)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    Hello {
        session: u64,
        vv: VersionVector,
        presence: Presence,
    },
    Ops(Vec<Op>),
    Presence(Presence),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ServerMsg {
    /// Reply to Hello: what the client is missing, and what the server has.
    /// When the client is far behind (or the ops it lacks were compacted
    /// away), `snapshot` carries the board state and `ops` is empty.
    Welcome {
        vv: VersionVector,
        snapshot: Option<Snapshot>,
        ops: Vec<Op>,
        peers: Vec<(u64, Presence)>,
    },
    Ops(Vec<Op>),
    /// The server has durably stored everything up to this version.
    Ack(VersionVector),
    Presence {
        session: u64,
        presence: Presence,
    },
    Left {
        session: u64,
    },
    /// The connection is being closed for a reason the user should see.
    Error(String),
}

pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    postcard::to_allocvec(msg).expect("encoding to a Vec cannot fail")
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, postcard::Error> {
    postcard::from_bytes(bytes)
}
