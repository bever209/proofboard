# Proofboard: design notes

## What has to be true

1. Anyone can edit at any time, including with no connection, and never waits on the network to see their own edit.
2. When everyone has received the same edits, everyone sees exactly the same board, whatever order the edits arrived in.
3. An edit the server has acknowledged is on disk.

The first rules out the usual design, where a server decides the order of edits and clients wait for it. The second is the definition of a CRDT. The third is the server's job.

## The document

A board is a map from element id to element. An id is a Lamport timestamp plus the id of the replica (browser tab) that made it. Ordering by (timestamp, replica) gives every replica the same total order, which is used for z-order and for breaking ties.

Each element has two last-writer-wins registers: position and visibility. Delete, undo and redo are all just writes to `visible`, so they merge like everything else. If one person deletes a stroke while another drags it, the stroke ends up deleted *and* at its new position, so an undo brings it back where the other person put it.

Strokes are immutable once finished. A stroke still being drawn is sent as ephemeral presence (like the cursor) so others see it live, and only becomes a real op on pointer-up. That keeps history small: one op per stroke instead of one per mouse move.

### Text: RGA

Each LaTeX box holds an RGA sequence. Every character has an id and is inserted "after" the character to its left at the time.

To merge an insert after character `r`, start just right of `r` and skip every character whose id is greater than the new one. This works because a character's id is always greater than the id of the character it was typed after: you can only type after something you have already seen, and Lamport clocks only move forward. So the characters you skip are exactly:
- the concurrent inserts at the same spot that sort first, and
- everything typed after those.

Every replica therefore lands on the same order. Deleted characters stay as tombstones so later inserts can still find their reference.

A paste or a burst of typing is sent as one op holding a run of characters with consecutive ids. Two people typing at the same spot at the same time get "abcxyz" or "xyzabc", never "axbycz". There is a test for exactly that case.

### Making text fast

The first version did 8,300 keystrokes per second on a 100K-character box. There were two O(n) steps in every keystroke:

- **Checking whether a character already existed.** It scanned the whole box. The check was redundant, because the version vector already guarantees each op is applied exactly once.
- **Turning a text-field index into a character id.** It rebuilt the list of all visible ids.

The fix is a cursor cache: a pair (visible index, position in the array) that is updated on every insert and delete, so it never goes stale. Inserting before the cursor shifts both numbers, and deleting before it shifts the index. Deleting the cursor's own character drops the cache. Typing is sequential, so the next lookup starts from the cached spot and is O(1).

Together with a position hint for id lookups, this took typing to 7 to 10 million ops/s and replay to about 10 million. A cache like this is exactly where subtle bugs live, so the property tests run with the cache on. I confirmed they fail when the cache adjustment is deliberately broken.

Random-position edits are still O(n) in the box size. That is fine for LaTeX, where a box rarely exceeds a few hundred characters. A rope or a B-tree would fix it for long documents.

## Sync

Ops carry `(replica, seq)`. A replica applies a given replica's ops in sequence order, so a version vector (replica → highest seq applied) says exactly which ops it has. An op whose dependencies haven't arrived yet waits in a pending buffer. An example is an insert after a character from someone else's op that hasn't come yet.

On connect:

1. The client sends `Hello { version vector }`.
2. The server replies `Welcome { ops the client lacks, server's version vector, who else is here }`.
3. The client sends every op the server lacks. That includes edits made offline, and edits from an earlier tab that were saved in IndexedDB but never uploaded.

After that, local edits are sent as they happen. The server applies each batch and commits it, then broadcasts it to the room and replies `Ack { version vector }` to the sender. The "Saved" / "3 unsynced" indicator comes from those acks.

An op that can never apply, such as a text insert aimed at a stroke from a buggy client, is recorded as a no-op. Otherwise every later op from that replica would be stuck behind it. Every replica makes the same decision, so they still converge.

## The server

Each board is an actor: a tokio task that owns that board's CRDT replica and its connections. All messages for a board go through its queue in order, so the hot path has no locks.

- **Group commit, twice.** When a board's actor picks up an Ops message, it first takes every other Ops message already waiting and commits them together. The SQLite writer thread does the same across boards: whatever arrived during the previous commit goes into the next transaction. Under load that is about 100 edits per flush, which is why throughput doesn't depend on how slow a flush is.
- **Durability means durable.** On macOS a plain `fsync` can leave data in the drive's cache, so the server turns on SQLite's `fullfsync` (`F_FULLFSYNC`). That costs about 15 ms per commit. Thanks to group commit, it changes latency but not throughput. The server acknowledges an edit only after it is committed. If storage fails, the board's actor closes every connection and exits, and the next connection reloads the board from storage. Clients still hold their unacknowledged edits and resend them.
- **Slow clients.** Each connection has a bounded outgoing queue. If it fills up, the server drops that connection rather than letting one bad network slow the whole room. The client reconnects and catches up through Hello/Welcome.
- **Unloading.** A board with no connections for 60 seconds is unloaded. Senders enqueue while holding the registry lock, and the actor checks that its queue is empty while holding the same lock, so a message can never be sent to an actor that just exited.

### Several servers: Redis

With `--redis`, each board is a Redis Stream:

- **Appending:** each server appends ops with XADD.
- **Receiving:** each server tails the stream with XREAD, which delivers other servers' ops. Its own ops come back too and are dropped by the version vector.
- **Loading:** a server that loads a board later reads the whole stream.
- **Cursors:** cursors and live strokes go over pub/sub, tagged with the sending server so it can ignore its own.

Any server can host any board, with no routing or ownership to manage. This is tested in CI against a real Redis instance.

## What I'd do next

- **Compaction.** Snapshot a board's state and drop old ops and tombstones once every replica has acknowledged them. Today the op log only grows.
- **Rooms with access control.** Today anyone with the link can edit.
- **A rope or B-tree under RGA,** for long text.
- **Pen pressure,** and shape recognition for circles and arrows.
