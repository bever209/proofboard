//! WebAssembly bindings: the browser's whole view of a board.
//!
//! The browser never touches CRDT internals or the wire format. It calls
//! edit methods, renders `elements_json()`, ships whatever
//! `next_outgoing()` returns over the WebSocket, and feeds received
//! messages to `receive()`.

use proofboard_core::{
    decode, encode, stroke, ClientMsg, Doc, Element, ElementKind, Id, Op, OpKind, Presence,
    ServerMsg, Snapshot, VersionVector,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use wasm_bindgen::prelude::*;

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ElementView {
    Stroke {
        id: String,
        x: f32,
        y: f32,
        color: u32,
        width: f32,
        pts: Vec<f32>,
    },
    Text {
        id: String,
        x: f32,
        y: f32,
        text: String,
    },
}

#[derive(Serialize)]
struct PeerView<'a> {
    session: String,
    name: &'a str,
    color: u32,
    cursor: Option<(f32, f32)>,
    drawing: Option<(f32, f32, Vec<f32>)>,
}

#[derive(Serialize, Default)]
struct Events {
    /// The board content changed: re-render.
    changed: bool,
    peers: bool,
    error: Option<String>,
}

#[wasm_bindgen]
pub struct Board {
    doc: Doc,
    session: u64,
    /// What we know the server has stored.
    server_vv: VersionVector,
    online: bool,
    outbox: VecDeque<Vec<u8>>,
    /// Local ops not yet handed to the socket. Kept apart from `outbox` so a
    /// burst of edits (a paste, a bulk import) goes out as one message.
    pending_ops: Vec<Op>,
    peers: BTreeMap<u64, Presence>,
    presence: Presence,
    revision: u32,
    /// Elements changed since the last `take_changes`, so the UI can update
    /// incrementally instead of re-reading the whole board.
    dirty: BTreeSet<Id>,
    /// Everything may have changed (load, rebase): send a full view.
    full: bool,
}

/// The element an op creates or changes.
fn touched(op: &Op) -> Id {
    match &op.kind {
        OpKind::Stroke { .. } | OpKind::Text { .. } => op.id(),
        OpKind::Move { target, .. }
        | OpKind::Visible { target, .. }
        | OpKind::Insert { target, .. }
        | OpKind::Delete { target, .. } => *target,
    }
}

fn view(e: &Element) -> ElementView {
    let (x, y) = e.pos.value;
    match &e.kind {
        ElementKind::Stroke { color, width, pts } => ElementView::Stroke {
            id: e.id.to_string(),
            x,
            y,
            color: *color,
            width: *width,
            pts: stroke::decode_points(pts),
        },
        ElementKind::Text(r) => ElementView::Text {
            id: e.id.to_string(),
            x,
            y,
            text: r.text(),
        },
    }
}

#[derive(Serialize)]
struct Changes {
    full: bool,
    upsert: Vec<ElementView>,
    remove: Vec<String>,
}

fn parse_id(s: &str) -> Result<Id, JsError> {
    s.parse().map_err(|e: String| JsError::new(&e))
}

#[wasm_bindgen]
impl Board {
    /// `session` is a random 64-bit id for this tab, split into two halves
    /// because JS numbers cannot hold it.
    #[wasm_bindgen(constructor)]
    pub fn new(session_hi: u32, session_lo: u32) -> Board {
        let session = (session_hi as u64) << 32 | session_lo as u64;
        Board {
            doc: Doc::new(session),
            session,
            server_vv: VersionVector::default(),
            online: false,
            outbox: VecDeque::new(),
            pending_ops: Vec::new(),
            peers: BTreeMap::new(),
            presence: Presence::default(),
            revision: 0,
            dirty: BTreeSet::new(),
            full: true,
        }
    }

    /// Restore ops saved by `save()` (from IndexedDB).
    /// Restore what `save()` stored (from IndexedDB): the board state plus
    /// the ops the server hadn't confirmed, which are uploaded on connect.
    pub fn load(&mut self, bytes: &[u8]) -> Result<(), JsError> {
        match decode::<(Snapshot, Vec<Op>)>(bytes) {
            Ok((snap, unsynced)) => self.doc = Doc::from_snapshot(self.session, snap, unsynced),
            Err(_) => {
                // Older format: the full op log.
                let ops: Vec<Op> = decode(bytes).map_err(|e| JsError::new(&e.to_string()))?;
                self.doc.apply(ops);
            }
        }
        self.revision += 1;
        self.full = true;
        Ok(())
    }

    /// State, not history: a snapshot plus only the ops the server has not
    /// confirmed, so local storage stays the size of the board.
    pub fn save(&self) -> Vec<u8> {
        encode(&(self.doc.snapshot(), self.doc.log_since(&self.server_vv)))
    }

    /// Changes whenever the visible board does, so the UI can skip re-renders.
    pub fn revision(&self) -> u32 {
        self.revision
    }

    /// Start a connection: returns the Hello message to send first.
    pub fn hello(&mut self, name: String, color: u32) -> Vec<u8> {
        self.online = false;
        self.outbox.clear();
        self.pending_ops.clear(); // still in the log; Welcome decides what to upload
        self.presence.name = name;
        self.presence.color = color;
        encode(&ClientMsg::Hello {
            session: self.session,
            vv: self.doc.version().clone(),
            presence: self.presence.clone(),
        })
    }

    pub fn disconnected(&mut self) {
        self.online = false;
        self.outbox.clear();
        self.pending_ops.clear();
        if !self.peers.is_empty() {
            self.peers.clear();
        }
    }

    pub fn is_online(&self) -> bool {
        self.online
    }

    /// Handle one message from the server. Returns JSON `{changed, peers, error}`.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<String, JsError> {
        let msg: ServerMsg = decode(bytes).map_err(|e| JsError::new(&e.to_string()))?;
        let mut ev = Events::default();
        match msg {
            ServerMsg::Welcome {
                vv,
                snapshot,
                ops,
                peers,
            } => {
                if let Some(snap) = snapshot {
                    // Far behind: take the server's state and re-apply our
                    // own unconfirmed edits on top.
                    self.doc.rebase(snap);
                    ev.changed = true;
                    self.full = true;
                }
                let applied = self.doc.apply(ops);
                self.dirty.extend(applied.iter().map(touched));
                ev.changed |= !applied.is_empty();
                self.server_vv = vv;
                // Upload whatever the server lacks: offline edits, or edits
                // from earlier sessions that never made it.
                let missing = self.doc.log_since(&self.server_vv);
                if !missing.is_empty() {
                    self.outbox.push_back(encode(&ClientMsg::Ops(missing)));
                }
                self.peers = peers
                    .into_iter()
                    .filter(|(s, _)| *s != self.session)
                    .collect();
                ev.peers = true;
                self.online = true;
            }
            ServerMsg::Ops(ops) => {
                for o in &ops {
                    if o.seq > self.server_vv.get(o.replica) {
                        self.server_vv.set(o.replica, o.seq);
                    }
                }
                let applied = self.doc.apply(ops);
                self.dirty.extend(applied.iter().map(touched));
                ev.changed = !applied.is_empty();
            }
            ServerMsg::Ack(vv) => {
                self.server_vv.merge(&vv);
                // The server has these now; we never need to upload them.
                if self.doc.log().len() > 512 {
                    self.doc.trim_log(&self.server_vv);
                }
            }
            ServerMsg::Presence { session, presence } => {
                if session != self.session {
                    self.peers.insert(session, presence);
                    ev.peers = true;
                }
            }
            ServerMsg::Left { session } => {
                ev.peers = self.peers.remove(&session).is_some();
            }
            ServerMsg::Error(e) => ev.error = Some(e),
        }
        if ev.changed {
            self.revision += 1;
        }
        Ok(serde_json::to_string(&ev).unwrap())
    }

    /// The next message to send, if any. Call until it returns undefined.
    pub fn next_outgoing(&mut self) -> Option<Vec<u8>> {
        if let Some(m) = self.outbox.pop_front() {
            return Some(m);
        }
        (!self.pending_ops.is_empty())
            .then(|| encode(&ClientMsg::Ops(std::mem::take(&mut self.pending_ops))))
    }

    /// Local ops the server has not confirmed yet.
    pub fn unsynced(&self) -> u32 {
        self.doc
            .log()
            .iter()
            .filter(|o| o.seq > self.server_vv.get(o.replica))
            .count() as u32
    }

    fn local(&mut self, ops: Vec<Op>) {
        if ops.is_empty() {
            return;
        }
        self.revision += 1;
        self.dirty.extend(ops.iter().map(touched));
        if self.online {
            self.pending_ops.extend(ops);
        }
    }

    /// What changed since the last call, as JSON `{full, upsert, remove}`:
    /// elements to add or replace (in z-order) and ids to drop. When `full`
    /// is set, `upsert` is the whole visible board.
    pub fn take_changes(&mut self) -> String {
        let c = if std::mem::take(&mut self.full) {
            self.dirty.clear();
            Changes {
                full: true,
                upsert: self
                    .doc
                    .elements()
                    .filter(|e| e.visible.value)
                    .map(view)
                    .collect(),
                remove: vec![],
            }
        } else {
            let mut c = Changes {
                full: false,
                upsert: vec![],
                remove: vec![],
            };
            for id in std::mem::take(&mut self.dirty) {
                match self.doc.element(id) {
                    Some(e) if e.visible.value => c.upsert.push(view(e)),
                    _ => c.remove.push(id.to_string()),
                }
            }
            c
        };
        serde_json::to_string(&c).unwrap()
    }

    /// `pts` are interleaved x, y relative to (x, y). Returns the new id.
    pub fn add_stroke(&mut self, x: f32, y: f32, color: u32, width: f32, pts: Vec<f32>) -> String {
        let op = self.doc.add_stroke(x, y, color, width, &pts);
        let id = op.id().to_string();
        self.local(vec![op]);
        id
    }

    pub fn add_text(&mut self, x: f32, y: f32, text: &str) -> String {
        let ops = self.doc.add_text(x, y, text);
        let id = ops[0].id().to_string();
        self.local(ops);
        id
    }

    pub fn move_element(&mut self, id: &str, x: f32, y: f32) -> Result<(), JsError> {
        let op = self.doc.move_element(parse_id(id)?, x, y);
        self.local(op.into_iter().collect());
        Ok(())
    }

    pub fn set_visible(&mut self, id: &str, visible: bool) -> Result<(), JsError> {
        let op = self.doc.set_visible(parse_id(id)?, visible);
        self.local(op.into_iter().collect());
        Ok(())
    }

    /// Replace `delete` code points at `index` with `insert`.
    pub fn edit_text(
        &mut self,
        id: &str,
        index: usize,
        delete: usize,
        insert: &str,
    ) -> Result<(), JsError> {
        let ops = self.doc.edit_text(parse_id(id)?, index, delete, insert);
        self.local(ops);
        Ok(())
    }

    /// Edit by character ids (see `Doc::edit_text_at`); the text field sends
    /// these so concurrent edits can never shift its positions. Returns the
    /// id of the last inserted character, or "" if nothing was inserted.
    pub fn edit_text_at(
        &mut self,
        id: &str,
        after: Option<String>,
        delete: Vec<String>,
        insert: &str,
    ) -> Result<String, JsError> {
        let after = after.map(|a| parse_id(&a)).transpose()?;
        let delete = delete
            .iter()
            .map(|d| parse_id(d))
            .collect::<Result<Vec<_>, _>>()?;
        let (ops, last) = self.doc.edit_text_at(parse_id(id)?, after, &delete, insert);
        self.local(ops);
        Ok(last.map(|l| l.to_string()).unwrap_or_default())
    }

    /// A text box's text and the ids of its visible characters, as JSON
    /// `{text, ids}` (ids are per Unicode scalar value, like the text).
    pub fn text_state(&self, id: &str) -> Result<String, JsError> {
        let (text, ids) = self
            .doc
            .text_with_ids(parse_id(id)?)
            .ok_or_else(|| JsError::new("not a text box"))?;
        let ids: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        Ok(serde_json::json!({ "text": text, "ids": ids }).to_string())
    }

    /// `{x, y, visible}` of one element, for undo.
    pub fn element_state(&self, id: &str) -> Result<String, JsError> {
        let el = self
            .doc
            .element(parse_id(id)?)
            .ok_or_else(|| JsError::new("no such element"))?;
        Ok(format!(
            r#"{{"x":{},"y":{},"visible":{}}}"#,
            el.pos.value.0, el.pos.value.1, el.visible.value
        ))
    }

    /// Visible elements in z-order, as JSON.
    pub fn elements_json(&self) -> String {
        let views: Vec<ElementView> = self
            .doc
            .elements()
            .filter(|e| e.visible.value)
            .map(view)
            .collect();
        serde_json::to_string(&views).unwrap()
    }

    /// Update our cursor and in-progress stroke for everyone else.
    /// `drawing` is empty when not drawing; otherwise origin-relative points.
    pub fn set_presence(
        &mut self,
        has_cursor: bool,
        x: f32,
        y: f32,
        ox: f32,
        oy: f32,
        drawing: Vec<f32>,
    ) {
        self.presence.cursor = has_cursor.then_some((x, y));
        self.presence.drawing =
            (!drawing.is_empty()).then(|| (ox, oy, stroke::encode_points(&drawing)));
        if self.online {
            self.outbox
                .push_back(encode(&ClientMsg::Presence(self.presence.clone())));
        }
    }

    pub fn peers_json(&self) -> String {
        let v: Vec<PeerView> = self
            .peers
            .iter()
            .map(|(s, p)| PeerView {
                session: format!("{s:x}"),
                name: &p.name,
                color: p.color,
                cursor: p.cursor,
                drawing: p
                    .drawing
                    .as_ref()
                    .map(|(x, y, d)| (*x, *y, stroke::decode_points(d))),
            })
            .collect();
        serde_json::to_string(&v).unwrap()
    }

    pub fn stats_json(&self) -> String {
        format!(
            r#"{{"ops":{},"pending":{},"elements":{},"unsynced":{}}}"#,
            self.doc.log().len(),
            self.doc.pending_len(),
            self.doc.elements().count(),
            self.unsynced()
        )
    }
}
