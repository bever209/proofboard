# Why Proofboard converges

This document proves the claims the rest of the docs rely on.

1. Replicas that have received the same edits are in the same state, whatever order the edits arrived in.
2. Nothing waits forever.
3. Each edit takes effect exactly once.
4. Catching up from a snapshot never loses an edit.

It also pins down exactly when two people's typing can interleave, and bounds the error of the stroke encoding. Each result names the tests that check it. Code references are to `crates/core/src`.

## Setup

An op has `(replica, seq, lamport, kind)`. Its id is `(lamport, replica)`, and ids are compared lexicographically. Every op of a given replica gets a distinct `seq`, counting up from 1. An insert of `k` characters uses the `k` ids `(lamport, r), (lamport+1, r), ..., (lamport+k-1, r)`, one per character.

Every replica keeps a clock `c`. Applying an op with span `k` sets `c = max(c, lamport + k - 1)`. A local op gets `lamport = c + 1` (`Doc::local`).

The **dependencies** of an op are:
- the previous op of the same replica (`seq - 1`);
- its target element, for Move, Visible, Insert and Delete;
- the character it is typed after, for Insert;
- the characters it deletes, for Delete.

An op is **ready** when the replica has applied all of its dependencies (`Doc::readiness`). `apply` buffers ops until they are ready.

## Lemma 1: ids grow along dependencies

*If op `o` depends on op `p`, every id of `o` is greater than every id of `p`.*

Proof. A replica creates `o` only after applying `p`. Applying `p` raised its clock to at least the largest id of `p`. The new op gets `lamport = c + 1`, which exceeds that. Within a run, ids increase by construction. ∎

Corollary: the dependency relation has no cycles, since ids strictly increase along every dependency chain.

## Lemma 2: nothing waits forever

*If a replica has received a set of ops `S` that contains all of its members' dependencies, then after `apply` returns, every op in `S` has been applied and nothing is pending.*

Proof. `apply` repeats passes over the pending ops in Lamport order, applying every op that is ready, until a pass applies nothing.

Suppose some op is still pending at the end. Let `o` be the pending op with the smallest id. By Lemma 1, each dependency of `o` has a smaller id, so none of them is pending. They are all in `S`, so they have all been applied. That makes `o` ready, and the last pass would have applied it. Contradiction. ∎

The tests `ops_wait_for_dependencies` and `causal_chains_every_order` deliver dependencies last, in every possible order.

The lemma assumes ops are well formed: their dependencies are real ops. A forged op that names a character nobody ever typed waits forever, and so do later ops from the same sender, since they must be applied in `seq` order. Every replica waits the same way, so they still agree. Only that sender's edits are stuck, and an honest client never produces such an op. Rejecting these at the server would need a timeout or validation against the whole history. That is not done.

## Lemma 3: each op takes effect exactly once

A replica records, per replica, the highest `seq` it has applied (its version vector `V`). It applies an op only when `seq = V[replica] + 1`, and drops any op with `seq ≤ V[replica]` (`Doc::seen`).

So the ops of each replica are applied in `seq` order. A duplicate is always dropped, because its `seq` is already covered. ∎

Every check in `exhaustive.rs` re-delivers every op a second time and requires the state not to change.

## Theorem 1: the state is a function of the set of applied ops

*Two replicas that have applied the same set of ops have the same elements, positions, visibility and text.*

The proof goes part by part. Each part of the state is defined directly from the set of ops, with no reference to the order they were applied in.

**Elements.** An element exists exactly when its creating op has been applied. Its kind, color, width and points come from that op alone.

**Position and visibility.** Each is a last-writer-wins register (`Lww`). The creating op writes the initial value with stamp = the creation id. Each later write replaces the value only if its id is greater than the current stamp. So after any sequence of writes, the register holds the value of the write with the largest id among all applied writes to it. That is a maximum over a set, so it does not depend on order. Ids are unique, so there are no ties.

**Invalid ops.** An op is invalid when it is an insert or delete aimed at a stroke. It is ready only once its target exists, and an element's kind never changes after creation. So every replica classifies it the same way, and applies it as a no-op.

**Text.** Theorem 2 below.

Together these give Theorem 1. With Lemmas 2 and 3, it gives **strong eventual consistency**: replicas that have received the same edits are in the same state, with nothing pending. ∎

The test `replicas_converge` runs 400 to 2,000 random cases with reordering and duplicates. The test `exhaustive.rs` tries every delivery order of every small scenario: 6.4 million orders across 41,000 scenarios.

## Theorem 2: RGA text has a canonical order

Define a tree on the characters of a text box (deleted ones included):
- The parent of a character is the character it was typed after: the `after` of its insert for the first character of a run, and the previous character of the run otherwise.
- A character inserted at the start has a virtual root as its parent.
- Siblings are ordered by **decreasing** id.

Let `T(S)` be the pre-order traversal of this tree for a set of applied ops `S`: a node, then its children's subtrees from largest id to smallest.

*Claim: after applying any set `S` in any order, the array stores exactly `T(S)`.*

Since `T(S)` depends only on `S`, the text (`T(S)` minus deleted characters) depends only on `S`. A delete only sets a flag on a node it waits for. That commutes with everything, and doing it twice changes nothing.

Proof, by induction on the number of inserted characters. The claim holds for the empty box.

Suppose the array holds `T` for the current set, and a new character `n` with parent `p` is integrated. `n` has no children yet, because any child would depend on `n`. In pre-order, `n` belongs immediately after the subtrees of the children of `p` with ids greater than `n`, and before the first child of `p` with a smaller id.

The integration loop (`Rga::insert`) starts at the position just after `p` and skips nodes while their id is greater than `id(n)`. We show it stops at exactly the right place.

- **Everything it should skip has a greater id.** These are the children of `p` with ids above `id(n)`, plus their descendants. By Lemma 1, a descendant's id is greater than its ancestor's. So every node in those subtrees has an id above `id(n)`, and all of them are skipped.
- **The first node after them has a smaller id.** There are two cases.
  - It is a child `c` of `p` with `id(c) < id(n)`. The loop stops before it. Correct.
  - It is the first node after the whole subtree of `p`, call it `q`. In pre-order, `q` is the next sibling of some node `s` on the path from the root to `p` (with `s = p` possible). Siblings come in decreasing id order, so `id(q) < id(s)`. By Lemma 1, `id(s) ≤ id(p)`, and `id(p) < id(n)`. So `id(q) < id(n)` and the loop stops. Correct.
  - If there is no such node, `n` goes at the end. Correct.

Later characters of the same run are the same case with `p` = the previous character. ∎

**The caches** (`hint` for id lookups, the visible-index cursor) only speed up finding a position. `find` checks the hinted positions for an exact id match and falls back to a full scan, so it returns the same position as a scan. The cursor's correctness is not proven here. It is checked by `text_edits_match_a_string`, which compares random edits against a plain `String`, and by deliberately breaking its update rule and confirming the tests fail.

## Theorem 3: when typing can interleave

*Forward typing never interleaves.* Suppose two people type runs at the same spot, each character after their own previous character, and nobody else types inside the runs. Then one run ends up entirely before the other.

Proof. Each run is a chain in the tree, hanging from the same parent `p`. Its first character is a child of `p`, and the rest are its descendants. In pre-order, a child's whole subtree is contiguous. So whichever first character has the larger id comes first, with its entire chain, followed by the other chain. ∎

The test `forward_typing_never_interleaves` checks this for runs of length 1 to 3, in every delivery order.

*Backward typing can interleave.* Suppose each person repeatedly types at the same position: every new character goes before their previous one. Then all of their characters are children of the same `p`. All four children are siblings, ordered only by id, so the two people's characters alternate in timestamp order. The test `backward_typing_can_interleave` pins down a concrete case: A types "21", B types "yx", and the result is "ay2x1b". This is a known property of RGA. Typing in a formula box is overwhelmingly forward, but the README does not claim more than Theorem 3.

## Theorem 4: catching up from a snapshot loses nothing

Notation:
- `ack` is what a client knows the server has stored. It only grows, and it is learned only from the server.
- `L` is the client's log.

*Invariant I: every op the client has applied is either covered by `ack` or present in `L`, and every op of the client's own session is in `L`.*

I holds at the start, because `L` is everything. Applying an op appends it to `L`. `trim_log(ack)` removes only ops covered by `ack`, and never the client's own ops. Saving to IndexedDB stores the state plus `log_since(ack)`. Restoring keeps exactly those ops in `L`, under a new session id, so the "own ops" part starts over. So I is preserved.

**Server side.** The server acknowledges an op only after it is committed to storage. After a restart, it reloads everything committed. A snapshot is taken only of committed state with nothing pending, and stored before the ops it covers are deleted. So the server never loses an acknowledged op.

The server's log holds exactly the ops applied since its `base`, the version vector of the snapshot it started from or last compacted to. That is because `compact` sets `base` to the current version and clears the log, and `from_snapshot` starts with an empty log. So when a client's version vector `W` covers `base`, `log_since(W)` is exactly what the client lacks. Otherwise `ops_since` returns `None`, and the server sends a snapshot.

**Rebase.** Let `V` be the snapshot's version vector. The client's new state is `V` plus `K = {o in L : o not covered by V}`, re-applied. By Theorem 1 this is well defined.

**One server.** Every op the client had applied is still there:
- An op covered by `V` is in the snapshot.
- An op not covered by `V` is not covered by `ack` either, because `ack ⊆ V`: everything the server acknowledged is in its state when it takes the snapshot, since its state only grows. By Invariant I, the op is in `L`, so it is in `K`.

`K` is causally closed on top of `V`: every dependency of an op in `K` is either covered by `V` or is itself in `K`. So by Lemma 2, nothing is left pending. The client then uploads `log_since(V)`, which includes `K`. ∎

**Several servers sharing Redis.** Here `ack ⊆ V` can fail. A client acknowledged by server A can reconnect to server B before B has read those ops from the stream. Two kinds of op matter.

- **The client's own ops.** Invariant I keeps all of them in `L`, so `K` re-applies every one that `V` lacks. This part of the invariant exists because of this case. The first version trimmed acknowledged own ops too. The client's next local edit then got a `seq` past the gap, and the missing op was dropped as a duplicate when it arrived. Writing this proof turned up that bug. The test `snapshot_from_a_lagging_server_keeps_our_own_ops` reproduces it: it failed before the fix and passes after.
- **Other people's ops** covered by `ack` but missing from `V`. These are durable in the stream, because A committed them before acknowledging. B applies them when it reads that far and broadcasts them to its clients, so the client gets them back. Until then it doesn't show them, and any of its own ops that depend on them wait (Lemma 2). So the state is eventually complete, but not immediately. That is the honest guarantee for this mode.

The property test `compaction_and_rebase_lose_nothing` runs one server and up to four clients with random compactions, offline periods, reloads under new session ids, and catch-up by ops or snapshot. Deliberately breaking `rebase`, by keeping only the current session's ops, or letting the server serve history it already deleted, makes it fail. The Redis store needs one more fact: a snapshot covering stream entries up to `c` may trim them only if no stored snapshot covers more. A Lua script checks this atomically.

## Lemma 4: the stroke encoding error

Each coordinate is stored as `q_i = round(Q x_i)` with `Q = 4`, as the integer delta `d_i = q_i - q_{i-1}`. Decoding sums the deltas, which gives `q_i` back exactly, because integer addition is exact. So

`|x_i - q_i / Q| ≤ 1 / (2Q) = 0.125 px` for every point,

with no accumulation along the stroke. Delta-encoding rounded floats would drift instead. This holds while `|Q x_i| < 2^31`, i.e. coordinates within about 500 million px. The test `round_trip_within_quantum` checks it.

## What is tested but not proven here

- The visible-index cursor cache: see Theorem 2.
- The server's actor plumbing: group commit, unloading, slow clients. These are covered by integration tests, not proofs.
- Redis compare-and-trim under real concurrency between servers: tested in CI with three servers, not proven.
