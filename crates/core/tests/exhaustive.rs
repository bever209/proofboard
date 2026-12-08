//! Exhaustive checks: instead of sampling delivery orders at random, try
//! every one. For each small scenario (replicas making concurrent edits
//! from a shared starting board), apply the combined ops in every possible
//! order and require the same final state, with nothing left waiting.
//! Within these bounds this is a proof by exhaustion of order-independence;
//! docs/PROOF.md proves it in general.

use proofboard_core::*;

/// The shared starting board: one text box "ab" and one stroke.
fn base() -> (Doc, Id, Id) {
    let mut d = Doc::new(1);
    let t = d.add_text(0.0, 0.0, "ab")[0].id();
    let s = d.add_stroke(5.0, 5.0, 0, 2.0, &[0.0, 0.0, 3.0, 3.0]).id();
    (d, t, s)
}

#[derive(Clone, Copy, Debug)]
enum Act {
    Ins(usize, char),
    Del(usize),
    Replace(usize),
    Move(bool, i8),
    Hide(bool),
    Show(bool),
    NewStroke,
}

/// Every action a replica may take on the base board.
fn actions() -> Vec<Act> {
    let mut v = vec![];
    for at in 0..=2 {
        v.push(Act::Ins(at, 'x'));
    }
    for at in 0..2 {
        v.push(Act::Del(at));
        v.push(Act::Replace(at));
    }
    for target in [false, true] {
        v.push(Act::Move(target, 1));
        v.push(Act::Hide(target));
        v.push(Act::Show(target));
    }
    v.push(Act::NewStroke);
    v
}

fn act(d: &mut Doc, t: Id, s: Id, a: Act, tag: char) {
    let text_len = d.element(t).unwrap().text().unwrap().chars().count();
    match a {
        Act::Ins(at, c) => {
            let c = if c == 'x' { tag } else { c };
            d.edit_text(t, at.min(text_len), 0, &c.to_string());
        }
        Act::Del(at) if at < text_len => {
            d.edit_text(t, at, 1, "");
        }
        Act::Replace(at) if at < text_len => {
            d.edit_text(t, at, 1, &tag.to_ascii_uppercase().to_string());
        }
        Act::Move(text, dx) => {
            d.move_element(if text { t } else { s }, dx as f32, tag as u8 as f32);
        }
        Act::Hide(text) => {
            d.set_visible(if text { t } else { s }, false);
        }
        Act::Show(text) => {
            d.set_visible(if text { t } else { s }, true);
        }
        Act::NewStroke => {
            d.add_stroke(tag as u8 as f32, 0.0, 1, 1.0, &[0.0, 0.0]);
        }
        _ => {}
    }
}

/// Heap's algorithm: call `f` with every permutation of `v`.
fn permutations<T: Clone>(v: &mut [T], f: &mut impl FnMut(&[T])) {
    fn go<T: Clone>(k: usize, v: &mut [T], f: &mut impl FnMut(&[T])) {
        if k <= 1 {
            f(v);
            return;
        }
        go(k - 1, v, f);
        for i in 0..k - 1 {
            if k.is_multiple_of(2) {
                v.swap(i, k - 1);
            } else {
                v.swap(0, k - 1);
            }
            go(k - 1, v, f);
        }
    }
    let n = v.len();
    go(n, v, f);
}

/// Apply `ops` (all concurrent with each other, made on top of `start`) in
/// every order, one op per delivery, and check every order gives `want`.
/// Returns the number of orders checked.
fn all_orders_agree(start: &Doc, ops: &[Op], want: &str) -> usize {
    let mut n = 0;
    let mut v = ops.to_vec();
    permutations(&mut v, &mut |order| {
        let mut d = start.clone();
        for op in order {
            d.apply([op.clone()]);
        }
        assert_eq!(d.pending_len(), 0, "ops stuck waiting for order {order:?}");
        assert_eq!(
            d.fingerprint(),
            want,
            "order-dependent result for {order:?}"
        );
        // Idempotence: everything again, duplicates included, changes nothing.
        d.apply(order.iter().cloned());
        assert_eq!(d.fingerprint(), want);
        n += 1;
    });
    n
}

fn scenario(per_replica: &[Vec<Act>]) -> (Doc, Vec<Op>, String) {
    let (start, t, s) = base();
    let mut all = Vec::new();
    for (r, acts) in per_replica.iter().enumerate() {
        let mut d = Doc::new(10 + r as u64);
        d.apply(start.log().to_vec());
        let before = d.log().len();
        for a in acts {
            act(&mut d, t, s, *a, (b'a' + r as u8 + 15) as char);
        }
        all.extend_from_slice(&d.log()[before..]);
    }
    // Reference: apply in one fixed order.
    let mut r = start.clone();
    r.apply(all.clone());
    (start, all, r.fingerprint())
}

#[test]
fn two_replicas_two_actions_each_every_order() {
    let acts = actions();
    let (mut scenarios, mut orders) = (0, 0);
    for a1 in &acts {
        for a2 in &acts {
            for b1 in &acts {
                for b2 in &acts {
                    let (start, ops, want) = scenario(&[vec![*a1, *a2], vec![*b1, *b2]]);
                    if ops.len() > 7 {
                        continue; // replacements emit two ops each; keep 7! orders max
                    }
                    orders += all_orders_agree(&start, &ops, &want);
                    scenarios += 1;
                }
            }
        }
    }
    eprintln!("{scenarios} scenarios, {orders} delivery orders, all identical");
    assert!(scenarios > 10_000);
}

#[test]
fn three_replicas_one_action_each_every_order() {
    let acts = actions();
    let (mut scenarios, mut orders) = (0, 0);
    for a in &acts {
        for b in &acts {
            for c in &acts {
                let (start, ops, want) = scenario(&[vec![*a], vec![*b], vec![*c]]);
                orders += all_orders_agree(&start, &ops, &want);
                scenarios += 1;
            }
        }
    }
    eprintln!("{scenarios} scenarios, {orders} delivery orders, all identical");
    assert_eq!(scenarios, acts.len().pow(3));
}

/// Causal chains, not just concurrent ops: replica B edits after seeing
/// A's edit, C after seeing B's. Every delivery order to a fourth replica
/// (dependencies arriving late included) must give the same board.
#[test]
fn causal_chains_every_order() {
    let acts = actions();
    let mut orders = 0;
    for a in &acts {
        for b in &acts {
            for c in &acts {
                let (start, t, s) = base();
                let mut d = start.clone();
                let mut ops = Vec::new();
                for (i, x) in [a, b, c].iter().enumerate() {
                    let mut r = Doc::new(20 + i as u64);
                    r.apply(d.log().to_vec());
                    let before = r.log().len();
                    act(&mut r, t, s, **x, (b'p' + i as u8) as char);
                    let new = r.log()[before..].to_vec();
                    d.apply(new.clone());
                    ops.extend(new);
                }
                orders += all_orders_agree(&start, &ops, &d.fingerprint());
            }
        }
    }
    eprintln!("{orders} delivery orders of causal chains, all identical");
}

/// Two people typing forward at the same spot (each character after their
/// previous one) never interleave, in any delivery order: one run ends up
/// entirely before the other. See docs/PROOF.md, Theorem 3.
#[test]
fn forward_typing_never_interleaves() {
    for la in 1..=3 {
        for lb in 1..=3 {
            let (start, t, _) = base();
            let mut a = Doc::new(30);
            let mut b = Doc::new(31);
            a.apply(start.log().to_vec());
            b.apply(start.log().to_vec());
            let before = start.log().len();
            for i in 0..la {
                a.edit_text(t, 1 + i, 0, "A");
            }
            for i in 0..lb {
                b.edit_text(t, 1 + i, 0, "B");
            }
            let mut ops = a.log()[before..].to_vec();
            ops.extend_from_slice(&b.log()[before..]);
            let mut v = ops.clone();
            permutations(&mut v, &mut |order| {
                let mut d = start.clone();
                d.apply(order.iter().cloned());
                let s = d.element(t).unwrap().text().unwrap();
                let (ra, rb) = ("A".repeat(la), "B".repeat(lb));
                assert!(
                    s == format!("a{ra}{rb}b") || s == format!("a{rb}{ra}b"),
                    "interleaved: {s}"
                );
            });
        }
    }
}

/// The known RGA limitation, pinned down so the docs stay honest: if two
/// people each type *backwards* (every character inserted at the same
/// spot, before their previous one), the runs can interleave.
#[test]
fn backward_typing_can_interleave() {
    let (start, t, _) = base();
    let mut a = Doc::new(30);
    let mut b = Doc::new(31);
    a.apply(start.log().to_vec());
    b.apply(start.log().to_vec());
    let before = start.log().len();
    for c in ["1", "2"] {
        a.edit_text(t, 1, 0, c);
        b.edit_text(t, 1, 0, if c == "1" { "x" } else { "y" });
    }
    let mut d = start.clone();
    d.apply(a.log()[before..].iter().chain(&b.log()[before..]).cloned());
    let s = d.element(t).unwrap().text().unwrap();
    // A typed "21" (2 before 1) and B typed "yx"; RGA orders the four
    // siblings purely by timestamp, so they alternate.
    assert_eq!(s, "ay2x1b");
}
