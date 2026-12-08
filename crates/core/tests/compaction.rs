//! Snapshots and compaction, modeled on the real topology: one server
//! replica and several clients. The server compacts at random moments;
//! clients go offline, edit, come back, and catch up either with ops or,
//! when the ops they need are gone, with a snapshot plus a rebase. Nobody
//! may lose an edit and everyone must converge.

use proofboard_core::*;
use proptest::prelude::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
    fn f(&mut self) -> f32 {
        (self.next() % 1000) as f32
    }
}

fn edit(d: &mut Doc, rng: &mut Rng) {
    let texts: Vec<Id> = d
        .elements()
        .filter(|e| matches!(e.kind, ElementKind::Text(_)))
        .map(|e| e.id)
        .collect();
    let ids: Vec<Id> = d.elements().map(|e| e.id).collect();
    match rng.below(6) {
        0 => {
            d.add_stroke(rng.f(), rng.f(), 0, 2.0, &[0.0, 0.0, rng.f(), rng.f()]);
        }
        1 => {
            d.add_text(rng.f(), rng.f(), "x");
        }
        2 if !ids.is_empty() => {
            d.move_element(ids[rng.below(ids.len())], rng.f(), rng.f());
        }
        3 if !ids.is_empty() => {
            d.set_visible(ids[rng.below(ids.len())], rng.chance(50));
        }
        _ if !texts.is_empty() => {
            let t = texts[rng.below(texts.len())];
            let len = d.element(t).unwrap().text().unwrap().chars().count();
            let at = rng.below(len + 1);
            let del = if rng.chance(30) {
                rng.below(len - at + 1)
            } else {
                0
            };
            d.edit_text(t, at, del, ["a", "\\pi", "", "^2"][rng.below(4)]);
        }
        _ => {
            d.add_text(rng.f(), rng.f(), "y");
        }
    }
}

struct Client {
    doc: Doc,
    /// What this client knows the server has stored.
    acked: VersionVector,
    online: bool,
}

/// What the real client does on connect: Hello -> Welcome (ops or
/// snapshot) -> upload what the server lacks.
fn connect(server: &mut Doc, c: &mut Client) {
    match server.ops_since(c.doc.version()) {
        Some(ops) => {
            c.doc.apply(ops);
        }
        None => c.doc.rebase(server.snapshot()),
    }
    let up = c.doc.log_since(server.version());
    server.apply(up);
    c.acked = server.version().clone();
    c.doc.trim_log(&c.acked);
    c.online = true;
}

fn run(seed: u64, clients: usize, steps: usize) {
    let mut rng = Rng(seed | 1);
    let mut server = Doc::new(0);
    let mut cs: Vec<Client> = (0..clients)
        .map(|i| Client {
            doc: Doc::new(10 + i as u64),
            acked: VersionVector::default(),
            online: false,
        })
        .collect();
    for c in cs.iter_mut() {
        connect(&mut server, c);
    }
    for _ in 0..steps {
        let i = rng.below(clients);
        match rng.below(10) {
            0..=5 => {
                // A local edit; online clients send it right away.
                let before = cs[i].doc.version().get(cs[i].doc.replica());
                edit(&mut cs[i].doc, &mut rng);
                if cs[i].online {
                    let new: Vec<Op> = cs[i]
                        .doc
                        .log()
                        .iter()
                        .filter(|o| o.replica == cs[i].doc.replica() && o.seq > before)
                        .cloned()
                        .collect();
                    let applied = server.apply(new);
                    for (j, other) in cs.iter_mut().enumerate() {
                        if j != i && other.online {
                            other.doc.apply(applied.clone());
                            other.acked.merge(server.version());
                            other.doc.trim_log(&other.acked);
                        }
                    }
                    let c = &mut cs[i];
                    c.acked = server.version().clone();
                    c.doc.trim_log(&c.acked);
                }
            }
            6 => cs[i].online = false,
            7 if !cs[i].online => connect(&mut server, &mut cs[i]),
            8 => server.compact(),
            _ => {
                // A reload: the client restores from its local copy (a
                // snapshot plus unsynced ops), under a fresh session id.
                let snap = cs[i].doc.snapshot();
                let unsynced = cs[i].doc.log_since(&cs[i].acked);
                let saved = encode(&(snap, unsynced));
                let (snap, unsynced): (Snapshot, Vec<Op>) = decode(&saved).unwrap();
                cs[i].doc = Doc::from_snapshot(1000 + rng.next() % 1_000_000, snap, unsynced);
                cs[i].online = false;
            }
        }
    }
    for c in cs.iter_mut() {
        c.online = false;
        connect(&mut server, c);
    }
    for c in cs.iter_mut() {
        connect(&mut server, c); // pick up what others uploaded after us
    }
    let want = server.fingerprint();
    for (i, c) in cs.iter().enumerate() {
        assert_eq!(c.doc.pending_len(), 0, "client {i} stuck");
        assert_eq!(
            c.doc.fingerprint(),
            want,
            "client {i} diverged (seed {seed})"
        );
    }
    // And the compacted server restored from its snapshot matches itself.
    let restored = Doc::from_snapshot(0, decode(&encode(&server.snapshot())).unwrap(), vec![]);
    assert_eq!(restored.fingerprint(), want);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(400)))]
    #[test]
    fn compaction_and_rebase_lose_nothing(seed in any::<u64>(), clients in 1usize..5, steps in 1usize..150) {
        run(seed, clients, steps);
    }
}

#[test]
fn offline_edits_survive_a_snapshot_rebase() {
    let mut server = Doc::new(0);
    let mut a = Doc::new(1);
    let t = a.add_text(0.0, 0.0, "x")[0].id();
    server.apply(a.log().to_vec());
    // A goes offline and edits; meanwhile someone else edits and the server compacts.
    a.edit_text(t, 1, 0, "^2");
    let mut b = Doc::new(2);
    b.apply(server.ops_since(b.version()).unwrap());
    b.edit_text(t, 0, 0, "f(x) = ");
    server.apply(b.log().to_vec());
    server.compact();
    // A can't be caught up with ops any more: snapshot + rebase.
    assert!(server.ops_since(a.version()).is_none());
    a.rebase(server.snapshot());
    server.apply(a.log_since(server.version()));
    assert_eq!(server.element(t).unwrap().text().unwrap(), "f(x) = x^2");
    assert_eq!(a.fingerprint(), server.fingerprint());
}

/// Found while writing docs/PROOF.md (Theorem 4). With several servers
/// sharing Redis, a client acked by server A can reconnect to server B
/// before B has read the client's ops from the stream. If B answers with
/// a snapshot, the snapshot lacks ops the client already trimmed from its
/// log. The client must still keep (and re-apply) its own ops, or its next
/// local op would skip a sequence number and the earlier op would later be
/// dropped as a duplicate.
#[test]
fn snapshot_from_a_lagging_server_keeps_our_own_ops() {
    let mut a = Doc::new(0); // server A
    let mut b = Doc::new(0); // server B, behind on the shared stream
    let mut c = Doc::new(5); // the client
    let t = c.add_text(0.0, 0.0, "x")[0].id();
    a.apply(c.log().to_vec());
    let acked = a.version().clone();
    // A acknowledged everything.
    c.trim_log(&acked);
    // Someone else's edits reach B, and B compacts.
    let mut d = Doc::new(6);
    d.add_stroke(1.0, 1.0, 0, 1.0, &[0.0, 0.0]);
    b.apply(d.log().to_vec());
    b.compact();
    // C reconnects to B, which hasn't read C's ops yet: snapshot path.
    assert!(b.ops_since(c.version()).is_none());
    c.rebase(b.snapshot());
    // A new local edit.
    c.add_stroke(2.0, 2.0, 0, 1.0, &[0.0, 0.0]);
    // B catches up on the stream (A's copy of C's ops), then gets C's upload.
    b.apply(a.log().to_vec());
    b.apply(c.log_since(b.version()));
    // C catches up from B.
    match b.ops_since(c.version()) {
        Some(ops) => {
            c.apply(ops);
        }
        None => c.rebase(b.snapshot()),
    }
    assert_eq!(c.pending_len(), 0);
    assert!(c.element(t).is_some(), "the client lost its own text box");
    assert_eq!(c.fingerprint(), b.fingerprint());
}
