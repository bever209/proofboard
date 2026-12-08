//! The UI keeps its own copy of the board, updated only from
//! `take_changes()`. After any mix of local edits, remote edits and
//! snapshot rebases, that copy must equal the full board exactly.

use proofboard_core::{decode, encode, ClientMsg, Doc, ServerMsg, VersionVector};
use proofboard_wasm::Board;
use proptest::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;

/// Sort key matching the board's z-order: (lamport, replica).
fn key(id: &str) -> (u64, u64) {
    let (l, r) = id.split_once('@').unwrap();
    (l.parse().unwrap(), u64::from_str_radix(r, 16).unwrap())
}

#[derive(Default)]
struct UiCopy(BTreeMap<(u64, u64), Value>);

impl UiCopy {
    fn apply(&mut self, json: &str) {
        let c: Value = serde_json::from_str(json).unwrap();
        if c["full"].as_bool().unwrap() {
            self.0.clear();
        }
        for id in c["remove"].as_array().unwrap() {
            self.0.remove(&key(id.as_str().unwrap()));
        }
        for e in c["upsert"].as_array().unwrap() {
            self.0.insert(key(e["id"].as_str().unwrap()), e.clone());
        }
    }
    fn as_list(&self) -> Value {
        Value::Array(self.0.values().cloned().collect())
    }
}

/// Deliver a's outgoing ops to b as if relayed by the server.
fn relay(a: &mut Board, b: &mut Board) {
    while let Some(m) = a.next_outgoing() {
        if let Ok(ClientMsg::Ops(ops)) = decode::<ClientMsg>(&m) {
            b.receive(&encode(&ServerMsg::Ops(ops))).unwrap();
        }
    }
}

fn online(b: &mut Board) {
    b.hello("t".into(), 0);
    let w = ServerMsg::Welcome {
        vv: VersionVector::default(),
        snapshot: None,
        ops: vec![],
        peers: vec![],
    };
    b.receive(&encode(&w)).unwrap();
    while b.next_outgoing().is_some() {}
}

fn run(seed: u64, steps: usize) {
    let mut x = seed | 1;
    let mut rnd = move |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut a, mut b) = (Board::new(1, 1), Board::new(2, 2));
    online(&mut a);
    online(&mut b);
    let mut ui = UiCopy::default();
    ui.apply(&b.take_changes());
    for _ in 0..steps {
        let els: Vec<Value> = serde_json::from_str(&b.elements_json()).unwrap();
        let pick = |r: u64| {
            els.get(r as usize % els.len().max(1))
                .map(|e| e["id"].as_str().unwrap().to_string())
        };
        match rnd(8) {
            0 => {
                b.add_stroke(rnd(100) as f32, 0.0, 0, 1.0, vec![0.0, 0.0, 1.0, 1.0]);
            }
            1 => {
                b.add_text(1.0, 1.0, "x");
            }
            2 => {
                if let Some(id) = pick(rnd(1000)) {
                    b.move_element(&id, rnd(50) as f32, 3.0).unwrap();
                }
            }
            3 => {
                if let Some(id) = pick(rnd(1000)) {
                    b.set_visible(&id, rnd(2) == 0).unwrap();
                }
            }
            4 => {
                if let Some(id) = els
                    .iter()
                    .find(|e| e["kind"] == "text")
                    .map(|e| e["id"].as_str().unwrap().to_string())
                {
                    b.edit_text(&id, 0, 0, "y").unwrap();
                }
            }
            5 => {
                // A remote user edits, and we receive it.
                a.add_stroke(rnd(100) as f32, 5.0, 0, 1.0, vec![0.0, 0.0]);
                relay(&mut a, &mut b);
            }
            6 => {
                // A full reload from local storage.
                let saved = b.save();
                b = Board::new(3, rnd(1 << 30) as u32);
                b.load(&saved).unwrap();
                online(&mut b);
            }
            _ => {
                // Catch up from a server snapshot (rebase).
                let saved = b.save();
                let (snap, _ops): (proofboard_core::Snapshot, Vec<proofboard_core::Op>) =
                    decode(&saved).unwrap();
                let server = Doc::from_snapshot(0, snap, vec![]);
                let w = ServerMsg::Welcome {
                    vv: server.version().clone(),
                    snapshot: Some(server.snapshot()),
                    ops: vec![],
                    peers: vec![],
                };
                b.receive(&encode(&w)).unwrap();
                while b.next_outgoing().is_some() {}
            }
        }
        // Sometimes the UI lags several changes behind; that must not matter.
        if rnd(3) != 0 {
            ui.apply(&b.take_changes());
            let full: Value = serde_json::from_str(&b.elements_json()).unwrap();
            assert_eq!(ui.as_list(), full, "UI copy diverged (seed {seed})");
        }
    }
    ui.apply(&b.take_changes());
    assert_eq!(
        ui.as_list(),
        serde_json::from_str::<Value>(&b.elements_json()).unwrap()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]
    #[test]
    fn incremental_changes_match_the_full_board(seed in any::<u64>(), steps in 1usize..80) {
        run(seed, steps);
    }
}

#[test]
fn a_burst_of_local_edits_is_one_message() {
    let mut b = Board::new(1, 1);
    online(&mut b);
    for i in 0..500 {
        b.add_stroke(i as f32, 0.0, 0, 1.0, vec![0.0, 0.0]);
    }
    let first = b.next_outgoing().unwrap();
    assert!(
        b.next_outgoing().is_none(),
        "expected a single batched message"
    );
    match decode::<ClientMsg>(&first).unwrap() {
        ClientMsg::Ops(ops) => assert_eq!(ops.len(), 500),
        _ => panic!("expected ops"),
    }
}
