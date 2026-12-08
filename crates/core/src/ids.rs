use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// A globally unique, totally ordered identifier: a Lamport timestamp plus
/// the replica that created it. Ordering by (lamport, replica) gives every
/// replica the same order for concurrent events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Id {
    pub lamport: u64,
    pub replica: u64,
}

impl Id {
    pub const fn new(lamport: u64, replica: u64) -> Self {
        Id { lamport, replica }
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{:x}", self.lamport, self.replica)
    }
}

impl std::str::FromStr for Id {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (l, r) = s.split_once('@').ok_or_else(|| format!("bad id {s:?}"))?;
        Ok(Id {
            lamport: l.parse().map_err(|_| format!("bad id {s:?}"))?,
            replica: u64::from_str_radix(r, 16).map_err(|_| format!("bad id {s:?}"))?,
        })
    }
}

/// For each replica, the highest sequence number applied. Ops from one
/// replica are applied in sequence order, so this summarizes exactly which
/// ops a replica has.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionVector(pub BTreeMap<u64, u64>);

impl VersionVector {
    pub fn get(&self, replica: u64) -> u64 {
        self.0.get(&replica).copied().unwrap_or(0)
    }
    pub fn set(&mut self, replica: u64, seq: u64) {
        self.0.insert(replica, seq);
    }
    /// Raise each entry to at least `other`'s.
    pub fn merge(&mut self, other: &VersionVector) {
        for (&r, &s) in &other.0 {
            let e = self.0.entry(r).or_insert(0);
            *e = (*e).max(s);
        }
    }
    /// True if every op covered by `other` is also covered by `self`.
    pub fn dominates(&self, other: &VersionVector) -> bool {
        other.0.iter().all(|(&r, &s)| self.get(r) >= s)
    }
}
