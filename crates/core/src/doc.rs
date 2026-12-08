use crate::ids::{Id, VersionVector};
use crate::rga::Rga;
use crate::stroke;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One change to a board. `(replica, seq)` identifies it for sync, and
/// `lamport` orders it against concurrent changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Op {
    pub replica: u64,
    pub seq: u64,
    pub lamport: u64,
    pub kind: OpKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OpKind {
    /// A finished pen stroke. `pts` are quantized deltas relative to (x, y).
    Stroke {
        x: f32,
        y: f32,
        color: u32,
        width: f32,
        pts: Vec<i32>,
    },
    /// An empty LaTeX text box; characters arrive as `Insert`s.
    Text {
        x: f32,
        y: f32,
    },
    Move {
        target: Id,
        x: f32,
        y: f32,
    },
    Visible {
        target: Id,
        visible: bool,
    },
    /// Insert a run of characters with ids `lamport, lamport+1, ...`.
    Insert {
        target: Id,
        after: Option<Id>,
        text: String,
    },
    Delete {
        target: Id,
        chars: Vec<Id>,
    },
}

impl Op {
    pub fn id(&self) -> Id {
        Id::new(self.lamport, self.replica)
    }
    /// How many Lamport values this op uses.
    pub fn span(&self) -> u64 {
        match &self.kind {
            OpKind::Insert { text, .. } => text.chars().count().max(1) as u64,
            _ => 1,
        }
    }
}

/// A last-writer-wins register: the write with the greatest id wins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lww<T> {
    pub value: T,
    pub stamp: Id,
}

impl<T> Lww<T> {
    fn set(&mut self, value: T, stamp: Id) -> bool {
        if stamp > self.stamp {
            self.value = value;
            self.stamp = stamp;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ElementKind {
    Stroke {
        color: u32,
        width: f32,
        pts: Vec<i32>,
    },
    Text(Rga),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Element {
    pub id: Id,
    pub kind: ElementKind,
    pub pos: Lww<(f32, f32)>,
    pub visible: Lww<bool>,
}

impl Element {
    pub fn points(&self) -> Option<Vec<f32>> {
        match &self.kind {
            ElementKind::Stroke { pts, .. } => Some(stroke::decode_points(pts)),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<String> {
        match &self.kind {
            ElementKind::Text(r) => Some(r.text()),
            _ => None,
        }
    }
}

enum Readiness {
    Ready,
    Wait,
    /// Can never apply (e.g. text insert into a stroke). Applied as a no-op
    /// so the sender's later ops are not blocked; every replica does the
    /// same, so they still converge.
    Invalid,
}

/// The full state of a board at some version, without its history.
/// Loading one is much faster than replaying every op, and lets the server
/// delete the ops it covers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub vv: VersionVector,
    pub clock: u64,
    pub elements: Vec<Element>,
}

/// A board replica.
#[derive(Clone, Debug)]
pub struct Doc {
    replica: u64,
    seq: u64,
    clock: u64,
    vv: VersionVector,
    elements: BTreeMap<Id, Element>,
    /// What the starting snapshot covered (empty if none). The server's log
    /// holds exactly the ops applied since; a client's log holds at least
    /// every op it may still need to upload.
    base: VersionVector,
    /// Applied ops, in the order applied (a causal order). See `base`.
    log: Vec<Op>,
    /// Ops received before their dependencies.
    pending: Vec<Op>,
}

impl Doc {
    pub fn new(replica: u64) -> Self {
        Doc {
            replica,
            seq: 0,
            clock: 0,
            vv: VersionVector::default(),
            elements: BTreeMap::new(),
            base: VersionVector::default(),
            log: Vec::new(),
            pending: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            vv: self.vv.clone(),
            clock: self.clock,
            elements: self.elements.values().cloned().collect(),
        }
    }

    /// Start from a snapshot. `log` lists ops already reflected in the
    /// snapshot that this replica should still keep (a client's unsynced
    /// ops when restoring from local storage); usually empty.
    pub fn from_snapshot(replica: u64, snap: Snapshot, log: Vec<Op>) -> Self {
        let seq = snap.vv.get(replica);
        Doc {
            replica,
            seq,
            clock: snap.clock,
            base: snap.vv.clone(),
            vv: snap.vv,
            elements: snap.elements.into_iter().map(|e| (e.id, e)).collect(),
            log,
            pending: Vec::new(),
        }
    }

    /// Forget history: everything applied so far is now covered by a
    /// snapshot (which the caller has stored).
    pub fn compact(&mut self) {
        self.base = self.vv.clone();
        self.log.clear();
    }

    /// Drop log entries a replica at `vv` already has (a client calls this
    /// with what the server has acknowledged). Our own ops are always kept:
    /// a server we reconnect to may not have read them yet (several servers
    /// sharing Redis), and `rebase` must be able to re-apply them, or our
    /// next local op would skip a sequence number. See docs/PROOF.md.
    pub fn trim_log(&mut self, vv: &VersionVector) {
        let me = self.replica;
        self.log
            .retain(|o| o.replica == me || o.seq > vv.get(o.replica));
    }

    /// Replace this replica's state with `snap` (newer state from the
    /// server), then re-apply every op of ours the snapshot doesn't
    /// include, such as edits made offline. Nothing in our log is lost.
    pub fn rebase(&mut self, snap: Snapshot) {
        let keep: Vec<Op> = self
            .log
            .iter()
            .chain(&self.pending)
            .filter(|o| o.seq > snap.vv.get(o.replica))
            .cloned()
            .collect();
        let seq = self.seq;
        *self = Doc::from_snapshot(self.replica, snap, Vec::new());
        self.seq = self.seq.max(seq);
        self.apply(keep);
    }

    pub fn base(&self) -> &VersionVector {
        &self.base
    }

    pub fn replica(&self) -> u64 {
        self.replica
    }
    pub fn version(&self) -> &VersionVector {
        &self.vv
    }
    pub fn log(&self) -> &[Op] {
        &self.log
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
    /// Elements in z-order (creation id order, the same on every replica).
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.elements.values()
    }
    pub fn element(&self, id: Id) -> Option<&Element> {
        self.elements.get(&id)
    }

    /// Ops a replica at `vv` is missing, in causal order, or `None` if
    /// some of them were compacted away (send a snapshot instead).
    pub fn ops_since(&self, vv: &VersionVector) -> Option<Vec<Op>> {
        vv.dominates(&self.base).then(|| self.log_since(vv))
    }

    /// Ops in our log that a replica at `vv` is missing (what a client
    /// uploads; it never needs the compacted part).
    pub fn log_since(&self, vv: &VersionVector) -> Vec<Op> {
        self.log
            .iter()
            .filter(|o| o.seq > vv.get(o.replica))
            .cloned()
            .collect()
    }

    fn seen(&self, op: &Op) -> bool {
        op.seq <= self.vv.get(op.replica)
    }

    fn readiness(&self, op: &Op) -> Readiness {
        if op.seq != self.vv.get(op.replica) + 1 {
            return Readiness::Wait;
        }
        let target = match &op.kind {
            OpKind::Stroke { .. } | OpKind::Text { .. } => return Readiness::Ready,
            OpKind::Move { target, .. }
            | OpKind::Visible { target, .. }
            | OpKind::Insert { target, .. }
            | OpKind::Delete { target, .. } => *target,
        };
        let Some(el) = self.elements.get(&target) else {
            return Readiness::Wait;
        };
        match (&op.kind, &el.kind) {
            (OpKind::Insert { after, .. }, ElementKind::Text(r)) => match after {
                Some(a) if !r.contains(*a) => Readiness::Wait,
                _ => Readiness::Ready,
            },
            (OpKind::Delete { chars, .. }, ElementKind::Text(r)) => {
                if chars.iter().all(|c| r.contains(*c)) {
                    Readiness::Ready
                } else {
                    Readiness::Wait
                }
            }
            (OpKind::Insert { .. } | OpKind::Delete { .. }, _) => Readiness::Invalid,
            _ => Readiness::Ready,
        }
    }

    fn integrate(&mut self, op: &Op, valid: bool) {
        self.vv.set(op.replica, op.seq);
        self.clock = self.clock.max(op.lamport + op.span() - 1);
        self.log.push(op.clone());
        if !valid {
            return;
        }
        let id = op.id();
        match &op.kind {
            OpKind::Stroke {
                x,
                y,
                color,
                width,
                pts,
            } => {
                self.elements.insert(
                    id,
                    Element {
                        id,
                        kind: ElementKind::Stroke {
                            color: *color,
                            width: *width,
                            pts: pts.clone(),
                        },
                        pos: Lww {
                            value: (*x, *y),
                            stamp: id,
                        },
                        visible: Lww {
                            value: true,
                            stamp: id,
                        },
                    },
                );
            }
            OpKind::Text { x, y } => {
                self.elements.insert(
                    id,
                    Element {
                        id,
                        kind: ElementKind::Text(Rga::new()),
                        pos: Lww {
                            value: (*x, *y),
                            stamp: id,
                        },
                        visible: Lww {
                            value: true,
                            stamp: id,
                        },
                    },
                );
            }
            OpKind::Move { target, x, y } => {
                if let Some(el) = self.elements.get_mut(target) {
                    el.pos.set((*x, *y), id);
                }
            }
            OpKind::Visible { target, visible } => {
                if let Some(el) = self.elements.get_mut(target) {
                    el.visible.set(*visible, id);
                }
            }
            OpKind::Insert {
                target,
                after,
                text,
            } => {
                if let Some(Element {
                    kind: ElementKind::Text(r),
                    ..
                }) = self.elements.get_mut(target)
                {
                    r.insert(*after, id, text);
                }
            }
            OpKind::Delete { target, chars } => {
                if let Some(Element {
                    kind: ElementKind::Text(r),
                    ..
                }) = self.elements.get_mut(target)
                {
                    for c in chars {
                        r.delete(*c);
                    }
                }
            }
        }
    }

    /// Apply ops from elsewhere, in any order, with duplicates. Ops whose
    /// dependencies are missing wait until they arrive. Returns the ops
    /// that were newly applied, in the order they were applied.
    pub fn apply(&mut self, ops: impl IntoIterator<Item = Op>) -> Vec<Op> {
        for op in ops {
            if !self.seen(&op) {
                self.pending.push(op);
            }
        }
        // An op's dependencies always have smaller Lamport times, so in
        // Lamport order almost everything applies in a single pass.
        self.pending.sort_by_key(|o| (o.lamport, o.replica, o.seq));
        let mut applied = Vec::new();
        loop {
            let mut progress = false;
            let mut waiting = Vec::new();
            for op in std::mem::take(&mut self.pending) {
                if self.seen(&op) {
                    continue;
                }
                match self.readiness(&op) {
                    Readiness::Wait => waiting.push(op),
                    r => {
                        self.integrate(&op, matches!(r, Readiness::Ready));
                        applied.push(op);
                        progress = true;
                    }
                }
            }
            self.pending = waiting;
            if !progress || self.pending.is_empty() {
                break;
            }
        }
        applied
    }

    fn local(&mut self, kind: OpKind) -> Op {
        self.seq = self.seq.max(self.vv.get(self.replica)) + 1;
        let op = Op {
            replica: self.replica,
            seq: self.seq,
            lamport: self.clock + 1,
            kind,
        };
        self.integrate(&op, true);
        op
    }

    /// `abs_pts` are interleaved x, y coordinates relative to (x, y).
    pub fn add_stroke(&mut self, x: f32, y: f32, color: u32, width: f32, abs_pts: &[f32]) -> Op {
        let pts = stroke::encode_points(abs_pts);
        self.local(OpKind::Stroke {
            x,
            y,
            color,
            width,
            pts,
        })
    }

    pub fn add_text(&mut self, x: f32, y: f32, text: &str) -> Vec<Op> {
        let create = self.local(OpKind::Text { x, y });
        let id = create.id();
        let mut ops = vec![create];
        if !text.is_empty() {
            ops.push(self.local(OpKind::Insert {
                target: id,
                after: None,
                text: text.to_string(),
            }));
        }
        ops
    }

    pub fn move_element(&mut self, target: Id, x: f32, y: f32) -> Option<Op> {
        self.elements
            .contains_key(&target)
            .then(|| self.local(OpKind::Move { target, x, y }))
    }

    pub fn set_visible(&mut self, target: Id, visible: bool) -> Option<Op> {
        self.elements
            .contains_key(&target)
            .then(|| self.local(OpKind::Visible { target, visible }))
    }

    /// Replace `delete` characters at `index` (in Unicode scalar values) with
    /// `insert`, the way a text field reports an edit.
    pub fn edit_text(&mut self, target: Id, index: usize, delete: usize, insert: &str) -> Vec<Op> {
        let Some(Element {
            kind: ElementKind::Text(r),
            ..
        }) = self.elements.get(&target)
        else {
            return vec![];
        };
        let index = index.min(r.len());
        let end = (index + delete).min(r.len());
        let (after, doomed) = if index == 0 {
            (None, r.visible_range(0, end))
        } else {
            let ids = r.visible_range(index - 1, end - index + 1);
            (Some(ids[0]), ids[1..].to_vec())
        };
        let mut ops = Vec::new();
        if !doomed.is_empty() {
            ops.push(self.local(OpKind::Delete {
                target,
                chars: doomed,
            }));
        }
        if !insert.is_empty() {
            ops.push(self.local(OpKind::Insert {
                target,
                after,
                text: insert.to_string(),
            }));
        }
        ops
    }

    /// Edit a text box by character ids rather than positions: delete
    /// `delete`, then insert `insert` after `after` (or at the start). This
    /// is what a text field should send, because ids mean the same thing on
    /// every replica no matter what other edits have arrived since the user
    /// last saw the text, while positions do not. Unknown ids are ignored.
    /// Returns the ops and the id of the last inserted character.
    pub fn edit_text_at(
        &mut self,
        target: Id,
        after: Option<Id>,
        delete: &[Id],
        insert: &str,
    ) -> (Vec<Op>, Option<Id>) {
        let Some(Element {
            kind: ElementKind::Text(r),
            ..
        }) = self.elements.get(&target)
        else {
            return (vec![], None);
        };
        let after = after.filter(|a| r.contains(*a));
        let doomed: Vec<Id> = delete.iter().copied().filter(|c| r.contains(*c)).collect();
        let mut ops = Vec::new();
        if !doomed.is_empty() {
            ops.push(self.local(OpKind::Delete {
                target,
                chars: doomed,
            }));
        }
        let mut last = None;
        if !insert.is_empty() {
            let op = self.local(OpKind::Insert {
                target,
                after,
                text: insert.to_string(),
            });
            last = Some(Id::new(op.lamport + op.span() - 1, op.replica));
            ops.push(op);
        }
        (ops, last)
    }

    /// A text box's visible characters and their ids.
    pub fn text_with_ids(&self, target: Id) -> Option<(String, Vec<Id>)> {
        match self.elements.get(&target) {
            Some(Element {
                kind: ElementKind::Text(r),
                ..
            }) => Some((r.text(), r.visible_ids())),
            _ => None,
        }
    }

    /// A canonical description of the visible state, for convergence tests.
    pub fn fingerprint(&self) -> String {
        let mut s = String::new();
        for el in self.elements.values() {
            let body = match &el.kind {
                ElementKind::Stroke { color, width, pts } => format!("S{color}/{width}/{pts:?}"),
                ElementKind::Text(r) => format!("T{:?}", r.text()),
            };
            s.push_str(&format!(
                "{} {:?} {} {}\n",
                el.id, el.pos.value, el.visible.value, body
            ));
        }
        s
    }
}
