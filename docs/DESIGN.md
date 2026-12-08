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

A paste or a burst of typing is sent as one op holding a run of characters with consecutive ids. Two people typing forward at the same spot at the same time get "abcxyz" or "xyzabc", never "axbycz". This is proven in [PROOF.md](PROOF.md) (Theorem 3) and checked in every delivery order. The guarantee is only for forward typing. If both people repeatedly type at the same position (each character before their previous one), RGA can interleave their characters. A test pins that case down too.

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

## Snapshots and compaction

Without compaction, a board's history only grows: every move, keystroke and undo stays forever, and a new user downloads and replays all of it. A board that someone has used for a semester could take seconds to open.

A **snapshot** is the board's state at a version vector: every element, including tombstones and hidden elements, since undo and later inserts still need them. The server takes one after `--compact-every` edits (10,000 by default):

1. It snapshots only committed state, with nothing waiting on missing dependencies. Edits are applied, then committed, before the check runs.
2. It stores the snapshot and deletes the ops it covers in the same SQLite transaction. It then gives the freed pages back to the file system (incremental vacuum). With `--no-reclaim-space`, SQLite keeps them and reuses them instead.
3. It drops the in-memory log. The document remembers the snapshot's version vector as its `base`.

On Hello, the server compares the client's version vector with `base`. If the client has everything up to the snapshot, it gets ops as before. If not (a new user, or one who was offline across a compaction), or if it is missing more than 2,000 ops, it gets the snapshot.

The interesting case is a client with **offline edits** that predate the snapshot's history. It can't just replace its state with the server's, or it would lose them. Instead it **rebases**: take the server's snapshot, then re-apply every op in its own log that the snapshot's version vector doesn't cover, then upload them as usual. For this to lose nothing, a client's log must keep at least every op the server might not have. So clients only trim log entries the server has acknowledged.

Browsers save to IndexedDB the same way: a snapshot plus the unacknowledged ops. Local storage stays the size of the board, and a reloaded tab (with a new session id) still uploads what an earlier tab never sent.

**With Redis**, a snapshot is stored with the last stream entry it covers, and the stream is trimmed up to that entry. Two servers can compact the same board at about the same time, and a stale snapshot must never replace a newer one: the entries the newer one trimmed would be gone. So a Lua script does the compare, store and trim atomically, and stores only a snapshot that covers more of the stream than the current one.

**Two things measurement caught:**

- **The vacuum did nothing at first.** SQLite's `incremental_vacuum` frees one page each time its result is stepped. My first version stepped it once through `execute_batch`, so compaction deleted the rows but left the file as large as before. The fix steps every row. The SQLite test now checks that no free pages remain, and I confirmed that check fails on the old code.
- **What I wrongly concluded at first.** After compaction, the load test's p99 looked worse. I ran 5 alternating trials of the old server and the new one, and the new one came out about 15 ms worse at p99. I blamed incremental vacuum mode, and briefly made shrinking opt-in. Those 5 runs were too few for a skewed, outlier-prone metric: one run of the *old* server had a p99 of 185 ms.

  A proper test settled it. I ran 12 alternating pairs of the same binary with and without vacuum mode, on an otherwise idle machine. I used a Mann-Whitney U test, because tail latencies are not normally distributed, and a bootstrap confidence interval for the difference in medians (`scripts/ab_stats.py`). Results:
  - p99: +3.4 ms, 95% CI −11 to +8 ms, p = 0.47.
  - p50: +0.65 ms, p = 0.10.

  Neither difference is distinguishable from noise. So shrinking is on by default again, and `--no-reclaim-space` opts out. An earlier set of 10 pairs, run while another heavy job shared the CPU, also found no significant difference (p = 0.38), but with p99 values of up to 300 ms. That is why the final measurement was done on a quiet machine.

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

## Large boards and text editing

The first browser client re-read the whole board after every message: export every element from WebAssembly as JSON, parse it, and redraw every stroke. That is fine for a hundred strokes. It is quadratic when a burst arrives as one message per stroke. A 5,000-stroke board never caught up in the benchmark.

Now:
- **Local edits** wait in `pending_ops` and go out as one message.
- **The WebAssembly side** records which elements each applied op touched. `take_changes()` returns only those (or everything after a load or rebase).
- **The UI's store** keeps elements sorted by id and applies the changes. It tells the ink layer whether new strokes can be drawn on top or the cache must be rebuilt.
- **The ink layer** is an offscreen canvas holding every finished stroke. It is rebuilt only on camera changes, removals, moves and drags, and then draws only strokes whose bounding box is on screen.
- **Remote changes** are applied at most once per animation frame. Local ones are applied immediately, so the UI never lags the user's own typing.

**A bug this exposed.** Deferring remote updates to the next frame broke concurrent typing in one formula: letters landed in the wrong order. The text field sent edits as positions ("insert at 7"), computed against the text it was showing. Once another person's edit had reached the CRDT but not yet the screen, those positions pointed at the wrong characters. The old code had the same race, just a narrower window.

The fix is to send edits the way the CRDT thinks about them: "insert after character `c`, delete characters `d1, d2`" (`Doc::edit_text_at`). Those ids mean the same thing on every replica, however stale the field's view is. The caret is anchored the same way, to the id of the character before it. The two-browser concurrent typing test failed on the position version and passes on the id version.

## What I'd do next

- **Tombstone collection.** Snapshots drop history, but deleted characters stay in the text CRDT forever, because an offline client might still insert next to one. Collecting them safely needs to know that every replica has moved past them.
- **Rooms with access control.** Today anyone with the link can edit.
- **A rope or B-tree under RGA,** for long text.
- **Pen pressure,** and shape recognition for circles and arrows.
