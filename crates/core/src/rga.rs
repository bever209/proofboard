//! RGA (Replicated Growable Array), the sequence CRDT behind text boxes.
//!
//! Every character gets a unique [`Id`] and remembers the character it was
//! typed after. To integrate an insert after `ref`, start just right of
//! `ref` and skip every node whose id is greater than the new one. Because
//! a character's id is always greater than the id of the character it was
//! typed after (Lamport clocks), the skipped nodes are exactly the
//! concurrent inserts at the same spot that sort first plus their
//! descendants, so every replica ends up with the same order. Deleted
//! characters stay as tombstones so later inserts can still find them.
//!
//! Storage is a flat Vec in document order. Two caches make the common
//! cases (typing, and replaying someone's typing) O(1) instead of O(n):
//! `hint`, the position of the last insert, for id lookups; and `cursor`,
//! a (visible index, position) pair, for turning a text-field index into a
//! position. Both are adjusted on every change, never trusted blindly.

use crate::ids::Id;
use serde::{Deserialize, Serialize};
use std::cell::Cell;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: Id,
    pub ch: char,
    pub deleted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Rga {
    nodes: Vec<Node>,
    visible: usize,
    #[serde(skip)]
    hint: Cell<usize>,
    /// `(v, p)`: the node at position `p` is the `v`-th visible one.
    #[serde(skip)]
    cursor: Cell<Option<(usize, usize)>>,
}

impl PartialEq for Rga {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
    }
}

impl Rga {
    pub fn new() -> Self {
        Self::default()
    }

    fn find(&self, id: Id) -> Option<usize> {
        let n = self.nodes.len();
        if n == 0 {
            return None;
        }
        let h = self.hint.get().min(n - 1);
        for k in [h, h + 1, h.wrapping_sub(1), h + 2] {
            if k < n && self.nodes[k].id == id {
                self.hint.set(k);
                return Some(k);
            }
        }
        let k = self.nodes.iter().position(|x| x.id == id)?;
        self.hint.set(k);
        Some(k)
    }

    pub fn contains(&self, id: Id) -> bool {
        self.find(id).is_some()
    }

    /// Visible characters.
    pub fn len(&self) -> usize {
        self.visible
    }

    pub fn is_empty(&self) -> bool {
        self.visible == 0
    }

    /// Position of the `v`-th visible node.
    fn pos_of_visible(&self, v: usize) -> Option<usize> {
        if v >= self.visible {
            return None;
        }
        let (mut cv, mut p) = match self.cursor.get() {
            Some((cv, cp)) if cv <= v => (cv, cp),
            _ => {
                let p = self.nodes.iter().position(|n| !n.deleted)?;
                (0, p)
            }
        };
        while cv < v {
            p += 1;
            if !self.nodes[p].deleted {
                cv += 1;
            }
        }
        self.cursor.set(Some((cv, p)));
        Some(p)
    }

    /// Ids of `count` visible characters starting at visible index `start`.
    pub fn visible_range(&self, start: usize, count: usize) -> Vec<Id> {
        let mut out = Vec::with_capacity(count);
        let Some(mut p) = self.pos_of_visible(start) else {
            return out;
        };
        while out.len() < count && p < self.nodes.len() {
            if !self.nodes[p].deleted {
                out.push(self.nodes[p].id);
            }
            p += 1;
        }
        out
    }

    /// Insert `chars` as a run: the first goes after `after` (or at the
    /// start), each next one after the previous. Ids are consecutive
    /// Lamport values starting at `start`. Callers apply each op once
    /// (the document's version vector deduplicates), so no duplicate check.
    pub fn insert(&mut self, after: Option<Id>, start: Id, chars: &str) {
        let mut pos = match after {
            None => 0,
            Some(a) => match self.find(a) {
                Some(i) => i + 1,
                None => return, // callers check readiness first
            },
        };
        for (i, ch) in chars.chars().enumerate() {
            let id = Id::new(start.lamport + i as u64, start.replica);
            while pos < self.nodes.len() && self.nodes[pos].id > id {
                pos += 1;
            }
            self.nodes.insert(
                pos,
                Node {
                    id,
                    ch,
                    deleted: false,
                },
            );
            self.visible += 1;
            // Keep the cursor pointing at the same node.
            if let Some((cv, cp)) = self.cursor.get() {
                if pos <= cp {
                    self.cursor.set(Some((cv + 1, cp + 1)));
                }
            }
            self.hint.set(pos);
            pos += 1;
        }
    }

    pub fn delete(&mut self, id: Id) {
        let Some(i) = self.find(id) else { return };
        if self.nodes[i].deleted {
            return;
        }
        self.nodes[i].deleted = true;
        self.visible -= 1;
        if let Some((cv, cp)) = self.cursor.get() {
            if i < cp {
                self.cursor.set(Some((cv - 1, cp)));
            } else if i == cp {
                self.cursor.set(None);
            }
        }
    }

    pub fn text(&self) -> String {
        self.nodes
            .iter()
            .filter(|n| !n.deleted)
            .map(|n| n.ch)
            .collect()
    }

    /// Ids of visible characters, in order.
    pub fn visible_ids(&self) -> Vec<Id> {
        self.nodes
            .iter()
            .filter(|n| !n.deleted)
            .map(|n| n.id)
            .collect()
    }

    pub fn len_with_tombstones(&self) -> usize {
        self.nodes.len()
    }
}
