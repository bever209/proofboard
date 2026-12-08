//! Property tests: replicas that make random concurrent edits and exchange
//! ops in random order, with duplicates and delays, must converge.

use proofboard_core::*;
use proptest::prelude::*;

/// Small deterministic PRNG so each proptest case is reproducible from its seed.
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
    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            v.swap(i, self.below(i + 1));
        }
    }
}

fn text_ids(d: &Doc) -> Vec<Id> {
    d.elements()
        .filter(|e| matches!(e.kind, ElementKind::Text(_)))
        .map(|e| e.id)
        .collect()
}

fn random_local_edit(d: &mut Doc, rng: &mut Rng) {
    let ids: Vec<Id> = d.elements().map(|e| e.id).collect();
    let texts = text_ids(d);
    match rng.below(10) {
        0 | 1 => {
            let pts: Vec<f32> = (0..rng.below(20) * 2).map(|_| rng.f() / 10.0).collect();
            d.add_stroke(rng.f(), rng.f(), rng.next() as u32, 2.0, &pts);
        }
        2 => {
            d.add_text(
                rng.f(),
                rng.f(),
                ["x^2", "\\frac{a}{b}", "", "e^{i\\pi}"][rng.below(4)],
            );
        }
        3 if !ids.is_empty() => {
            d.move_element(ids[rng.below(ids.len())], rng.f(), rng.f());
        }
        4 if !ids.is_empty() => {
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
            let ins = ["a", "bc", "+", "\\sum", "", "π"][rng.below(6)];
            d.edit_text(t, at, del, ins);
        }
        _ => {
            d.add_text(rng.f(), rng.f(), "y");
        }
    }
}

fn deliver_some(from: &Doc, to: &mut Doc, rng: &mut Rng) {
    let mut ops: Vec<Op> = from
        .log()
        .iter()
        .filter(|_| rng.chance(60))
        .cloned()
        .collect();
    // Duplicates and reordering, like a flaky network with retries.
    let dups: Vec<Op> = ops.iter().filter(|_| rng.chance(20)).cloned().collect();
    ops.extend(dups);
    rng.shuffle(&mut ops);
    to.apply(ops);
}

fn run(seed: u64, replicas: usize, steps: usize) {
    let mut rng = Rng(seed | 1);
    let mut docs: Vec<Doc> = (0..replicas).map(|i| Doc::new(100 + i as u64)).collect();
    for _ in 0..steps {
        if rng.chance(65) {
            let r = rng.below(replicas);
            random_local_edit(&mut docs[r], &mut rng);
        } else {
            let a = rng.below(replicas);
            let b = rng.below(replicas);
            if a != b {
                let from = docs[a].clone();
                deliver_some(&from, &mut docs[b], &mut rng);
            }
        }
    }
    // Full anti-entropy: everyone sends everyone everything, shuffled.
    let all: Vec<Op> = docs.iter().flat_map(|d| d.log().to_vec()).collect();
    for d in docs.iter_mut() {
        let mut ops = all.clone();
        rng.shuffle(&mut ops);
        d.apply(ops);
    }
    let want = docs[0].fingerprint();
    for (i, d) in docs.iter().enumerate() {
        assert_eq!(d.pending_len(), 0, "replica {i} has ops stuck waiting");
        assert_eq!(
            d.version(),
            docs[0].version(),
            "replica {i} version differs"
        );
        assert_eq!(d.fingerprint(), want, "replica {i} diverged (seed {seed})");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(std::env::var("PROPTEST_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(400)))]

    #[test]
    fn replicas_converge(seed in any::<u64>(), replicas in 2usize..5, steps in 1usize..120) {
        run(seed, replicas, steps);
    }

    /// One replica's text matches a plain String receiving the same edits.
    #[test]
    fn text_edits_match_a_string(edits in prop::collection::vec((0usize..50, 0usize..4, "[a-z\\\\{}^]{0,3}"), 0..60)) {
        let mut d = Doc::new(1);
        let t = d.add_text(0.0, 0.0, "")[0].id();
        let mut model: Vec<char> = vec![];
        for (at, del, ins) in edits {
            let at = at.min(model.len());
            let del = del.min(model.len() - at);
            d.edit_text(t, at, del, &ins);
            model.splice(at..at + del, ins.chars());
        }
        prop_assert_eq!(d.element(t).unwrap().text().unwrap(), model.into_iter().collect::<String>());
    }

    /// Ops survive a round trip through the wire encoding.
    #[test]
    fn encoding_round_trips(seed in any::<u64>()) {
        let mut rng = Rng(seed | 1);
        let mut d = Doc::new(7);
        for _ in 0..30 { random_local_edit(&mut d, &mut rng); }
        let msg = ClientMsg::Ops(d.log().to_vec());
        let back: ClientMsg = decode(&encode(&msg)).unwrap();
        prop_assert_eq!(back, msg);
    }
}

#[test]
fn concurrent_runs_do_not_interleave() {
    let mut a = Doc::new(1);
    let t = a.add_text(0.0, 0.0, "=")[0].id();
    let mut b = Doc::new(2);
    b.apply(a.log().to_vec());
    let at = a.element(t).unwrap().text().unwrap().len();
    a.edit_text(t, at, 0, "abc");
    b.edit_text(t, at, 0, "xyz");
    a.apply(b.log().to_vec());
    b.apply(a.log().to_vec());
    let s = a.element(t).unwrap().text().unwrap();
    assert_eq!(s, b.element(t).unwrap().text().unwrap());
    assert!(s == "=abcxyz" || s == "=xyzabc", "interleaved: {s}");
}

#[test]
fn delete_and_concurrent_move_both_apply() {
    let mut a = Doc::new(1);
    let id = a.add_stroke(0.0, 0.0, 0, 2.0, &[0.0, 0.0, 5.0, 5.0]).id();
    let mut b = Doc::new(2);
    b.apply(a.log().to_vec());
    a.set_visible(id, false);
    b.move_element(id, 50.0, 50.0);
    a.apply(b.log().to_vec());
    b.apply(a.log().to_vec());
    assert_eq!(a.fingerprint(), b.fingerprint());
    let el = a.element(id).unwrap();
    assert!(!el.visible.value);
    assert_eq!(el.pos.value, (50.0, 50.0));
}

#[test]
fn ops_wait_for_dependencies() {
    let mut a = Doc::new(1);
    let t = a.add_text(0.0, 0.0, "ab")[0].id();
    a.edit_text(t, 2, 0, "c");
    let mut ops = a.log().to_vec();
    ops.reverse(); // dependencies arrive last
    let mut b = Doc::new(2);
    let applied = b.apply(ops.drain(..1)); // only the final insert
    assert!(applied.is_empty());
    assert_eq!(b.pending_len(), 1);
    b.apply(ops);
    assert_eq!(b.pending_len(), 0);
    assert_eq!(b.element(t).unwrap().text().unwrap(), "abc");
}

#[test]
fn invalid_ops_do_not_block_later_ones() {
    let mut a = Doc::new(1);
    let s = a.add_stroke(0.0, 0.0, 0, 1.0, &[]).id();
    // A buggy or malicious client: a text insert aimed at a stroke.
    let bad = Op {
        replica: 9,
        seq: 1,
        lamport: 50,
        kind: OpKind::Insert {
            target: s,
            after: None,
            text: "x".into(),
        },
    };
    let good = Op {
        replica: 9,
        seq: 2,
        lamport: 51,
        kind: OpKind::Move {
            target: s,
            x: 3.0,
            y: 4.0,
        },
    };
    a.apply([bad, good]);
    assert_eq!(a.element(s).unwrap().pos.value, (3.0, 4.0));
}

/// Edits by id keep their meaning even when the text changed underneath
/// (an edit computed against a stale view): this is what the text field
/// relies on. Positions would land in the wrong place; ids cannot.
#[test]
fn id_anchored_edits_survive_a_stale_view() {
    let mut a = Doc::new(1);
    let t = a.add_text(0.0, 0.0, "x^2")[0].id();
    let (_, ids) = a.text_with_ids(t).unwrap(); // what A's text field shows
                                                // Before A's edit is computed, B's edit lands: "r^2 = " at the start.
    let mut b = Doc::new(2);
    b.apply(a.log().to_vec());
    b.edit_text(t, 0, 0, "r^2 = ");
    a.apply(b.log().to_vec());
    // A types " + y^2" after the last character it saw, and deletes "^2"
    // into "^{2}", all from the stale view.
    a.edit_text_at(t, Some(ids[2]), &[], " + y^2");
    a.edit_text_at(t, Some(ids[0]), &ids[1..3], "^{2}");
    assert_eq!(a.element(t).unwrap().text().unwrap(), "r^2 = x^{2} + y^2");
}
