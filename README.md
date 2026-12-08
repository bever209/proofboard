# Proofboard

A shared whiteboard for math. Several people draw and write LaTeX on the same board at once, see each other's cursors and half-finished strokes live, and keep working when the connection drops. Edits made offline merge automatically when it comes back, with no conflicts and nothing lost.

I built it with the middle school math program I run in mind: we work through problems together over Zoom, and screen sharing makes everyone but the presenter a spectator.

![two browsers editing one board, one of them offline](docs/img/demo.gif)

*Two browsers on one board, recorded by a Playwright script ([`web/e2e/demo.spec.ts`](web/e2e/demo.spec.ts)):*
1. *Ink appears live on the other screen as it is drawn.*
2. *LaTeX renders as it is typed.*
3. *The left user then goes offline and keeps working ("4 unsynced") while the right user adds a formula.*
4. *When the left user reconnects, both sets of edits merge.*

![two people working on a proof](docs/img/board.png)

*A still: Ramanujan's cursor and the circle he is still drawing show up live for Noether.*

## How it works

The core is a **CRDT** (conflict-free replicated data type) that I wrote in **Rust**. It is compiled to **WebAssembly** for the browser and runs natively on the server, so every copy of a board merges edits with exactly the same code.

```
 browser tab                                          server (Rust, tokio + axum)
 ┌─────────────────────────────┐   WebSocket,        ┌───────────────────────────────┐
 │ React + TypeScript UI        │   binary messages   │ one actor task per board       │
 │ canvas ink, KaTeX overlays   │ ◀────────────────▶ │  same CRDT (native)            │
 │ CRDT core (Rust → WASM)      │                     │  group commit to storage       │
 │ IndexedDB copy of every op   │                     │  fan-out to the room           │
 │ service worker (offline app) │                     └──────┬───────────────┬────────┘
 └─────────────────────────────┘                            │ SQLite (one   │ Redis Streams + pub/sub
                                                             │ server)       │ (several servers)
```

- **Strokes and text boxes** are elements with last-writer-wins registers for position and visibility (delete and undo are visibility changes, so they merge too).
- **Text inside a LaTeX box** is an RGA sequence CRDT, so two people typing in the same formula interleave correctly instead of overwriting each other.
- **Sync** uses version vectors. On connect, the client says what it has, the server sends what it's missing, and the client uploads what the server is missing, such as everything done offline. After that, ops stream both ways.
- **Offline** support comes from two pieces. Every op is kept in IndexedDB, and a service worker caches the app, so a board opens and stays editable with no network.
- **Compaction.** After 10,000 edits, a board's server saves a snapshot of the state and deletes the history it covers, both on disk and in memory. New users join from the snapshot instead of replaying every edit ever made. A user who was offline across a compaction gets the snapshot too, and their offline edits are re-applied on top of it, so nothing is lost. Browsers save the same way: a snapshot plus only the edits the server hasn't confirmed.
- **Storage** is pluggable. A single server uses SQLite, with one writer thread that commits edits from every board together. Several servers share boards through Redis: each board is a Redis Stream that is both the durable log and the fan-out channel, and cursors go over pub/sub.

## Results

Measured on an Apple M3 Pro laptop. Raw output is in [`docs/bench/`](docs/bench).

**Server load** (`proofboard-loadtest sync`):
- **Setup:** 1,000 WebSocket clients in 100 boards of 10, each client drawing 40-point strokes.
- **Durability:** SQLite in WAL mode with `synchronous=FULL` and `fullfsync=ON`, so every acknowledged edit is flushed all the way to stable storage.

| strokes/s (whole server) | deliveries/s | delivery p50 / p99 | commit p50 / p99 | delivered |
|---|---|---|---|---|
| 4,757 | 42,812 | 16.8 / 40.4 ms | 16.9 / 40.5 ms | 100% |
| 9,401 | 84,612 | 19.4 / 45.6 ms | 19.5 / 45.9 ms | 100% |
| 18,736 | 168,621 | 17.1 / 34.1 ms | 17.3 / 34.3 ms | 100% |
| **37,408** | **336,671** | 22.2 / 37.4 ms | 22.4 / 37.4 ms | 100% |

Zero errors in every run.
- **When these numbers are from:** this table was measured before compaction existed. These boards stay under 10,000 edits, so compaction never runs here. The A/B test below found no detectable latency change from the SQLite vacuum mode compaction uses.
- **Why latency stays flat:** one full flush to disk takes about 15 ms on this machine, which is where the latency floor comes from. The latency barely moves as the load grows 8x, because group commit packs about **100 edits into each flush**.
- **The cost of real durability:** with the plain `fsync` most setups use on macOS, the same workload has p50 latency under 1 ms. The difference is the cost of making sure an acknowledged stroke survives a power cut.

**Joining a board with a long history** (`proofboard-loadtest join`):
- **Setup:** one board with 502,050 edits (2,000 strokes, 200,000 keystrokes in 50 LaTeX boxes, 300,000 moves), then a fresh user joins. Each number is the median of 5 joins, from 2 runs per mode ([`join.jsonl`](docs/bench/join.jsonl)).

| | history only (`--compact-every 0`) | snapshots, `--no-reclaim-space` | snapshots (default) |
|---|---|---|---|
| Time for a new user to join | 120 to 123 ms | 9 to 12 ms (about 12x faster) | 11 ms |
| Data sent to them | 9.3 MB | 1.6 MB | 1.6 MB |
| SQLite file on disk | 39.3 MB | 28 to 32 MB, then stops growing | 1.7 MB (23x smaller) |

- **Without reclaiming:** with `--no-reclaim-space`, SQLite keeps the space compaction freed and reuses it, so the file stays at the largest size it reached. Here that is big because the benchmark uploads about 400,000 edits in one burst before the first compaction runs.
- **What reclaiming costs:** shrinking needs SQLite's incremental vacuum mode, which adds bookkeeping writes to commits. In 12 alternating pairs of the 1,000-client load test, I measured p99 delivery +3.4 ms (95% bootstrap CI −11 to +8 ms, Mann-Whitney p = 0.47) and p50 +0.65 ms (p = 0.10). That is too small to tell apart from noise, so it is on by default. Raw trials: [`reclaim_ab.jsonl`](docs/bench/reclaim_ab.jsonl). Analysis: [`scripts/ab_stats.py`](scripts/ab_stats.py).

On boards that are mostly pen strokes, the gain is smaller (81 to 28 ms in my test), because a stroke's points are state, not history.

**Large boards in the browser** (`PERF=1 npx playwright test largeboard`, Chrome):
- **Setup:** one user watches a board while another adds strokes one at a time. The numbers are the watcher's cost per change.

| strokes on the board | before: update + draw per change | after: update + draw per change | after: one frame while panning |
|---|---|---|---|
| 1,000 | 6.9 + 1.1 ms | 0.1 + 0.2 ms | 0.6 ms |
| 5,000 | never caught up (over 2 min) | 0.2 + 0.2 ms | 1.6 ms |
| 20,000 | not attempted | 1.5 + 0.2 ms | 3.8 ms (p95 6.4) |

- **What was wrong:** every received message re-exported the whole board from WebAssembly as JSON, and every frame redrew every stroke. A burst of strokes, sent one message each, made catching up quadratic.
- **The fix, in three parts:**
  - Local edits are batched into one message.
  - The WebAssembly side reports only the elements that changed, and the UI applies them at most once per animation frame.
  - Finished strokes are drawn once into a cached layer. New strokes are added to it on top; panning redraws only what is on screen.

**CRDT** (`proofboard-loadtest crdt`):

| | |
|---|---|
| Typing into one text box (one op per keystroke, 100K chars) | 7 to 10 million ops/s |
| Replaying another user's 100K edits | about 10 million ops/s |
| Merging two replicas after 20,000 offline edits each | about 120 ms |
| A 200-point stroke on the wire | 422 bytes (17x smaller than the same stroke as JSON) |
| WebAssembly module | 207 KB (78 KB gzipped) |

Typing started at 8,300 ops/s. Two caches in the sequence CRDT took it past 7 million: one finds the last edited position, the other maps a text-field index to a position. Both are adjusted on every change, and [`docs/DESIGN.md`](docs/DESIGN.md) explains how.

## Testing

| What | How |
|---|---|
| Proof | [`docs/PROOF.md`](docs/PROOF.md) proves convergence (strong eventual consistency), that nothing waits forever, exactly-once application, the RGA ordering, when typing can interleave, that snapshot catch-up loses nothing, and the stroke encoding's error bound. Writing it found a real bug (see Theorem 4), now fixed and covered by a test. |
| Every delivery order | For small scenarios, instead of sampling, the tests try every possible delivery order. That covers 41,000 scenarios of 2 or 3 users making concurrent or causally chained edits: 6.4 million orders, every one ending in the identical state, with duplicate delivery changing nothing. Breaking the RGA rule or the last-writer-wins comparison makes them fail. |
| Convergence | Property-based tests ([proptest](https://github.com/proptest-rs/proptest)) with 2 to 4 replicas making random concurrent edits and exchanging ops in random order, with duplicates and delays. Every replica must end in the identical state. Runs 400 cases locally and 2,000 in CI. |
| The tests can fail | Deliberately breaking the RGA ordering rule, the last-writer-wins comparison, or the position cache makes the property tests fail. I checked each one. |
| Text | Random edit sequences must match a plain `String` receiving the same edits. |
| Compaction | A property test models the real setup: one server and several clients. The server compacts at random moments while clients go offline, edit, reload from local storage under new session ids, and catch up through ops or snapshots. Nothing may be lost and everyone must converge. Breaking the rebase step, or letting the server serve history it already deleted, makes it fail. |
| Server | Real server and real WebSockets, driven by the same client code the browser runs (compiled natively): sync, offline merge, late joiners, SQLite restart, compaction (history really deleted, the file really shrunk, restart from a snapshot, an offline user rejoining after compaction, Redis stream trimming across three servers), uploads from a closed tab's local copy, malformed input, and two servers sharing a board through Redis (in CI). |
| Browser | [Playwright](https://playwright.dev) drives two separate browser sessions with mouse and keyboard: live strokes and LaTeX, two people typing in the same formula at once, offline edits merging, reload from IndexedDB, undo/redo/move/erase, cursors, and a late joiner plus an offline user catching up after the server compacts. All 7 pass repeatedly (21/21 in a 3x run). |
| Web logic | Vitest unit tests for text diffing (in code points, not UTF-16), hit testing, the camera, and the UI's incremental element store (checked against a naive rebuild over 3,000 random changes). |
| Incremental updates | A property test runs random local edits, remote edits, reloads and snapshot rebases. A UI copy that is updated only from the change feed must equal the full board every time. Dropping removals from the feed makes it fail. |
| Limits | The server enforces a per-connection token bucket (2,000 edits/s, bursts of 50,000 for offline uploads) and per-edit size limits, and closes offenders with an error. Tests cover a flood, an oversized stroke, and a legitimate 20,000-edit offline upload. |

CI runs formatting, Clippy with warnings as errors, all of the above (with a real Redis service), and a Docker build plus a smoke test.

## Run it

Needs Rust (with the `wasm32-unknown-unknown` target), `wasm-bindgen-cli` 0.2.130 and Node 22.

```sh
scripts/build-wasm.sh                        # CRDT core → web/src/wasm
(cd web && npm ci && npm run build)
cargo run --release -p proofboard-server -- --static-dir web/dist
# open http://127.0.0.1:8080 and share the /b/<board> link (or open it in a second window)
```

Development with hot reload: run the server, then `cd web && npm run dev` (it proxies WebSockets to the server).

Other modes:
- `--memory` keeps nothing on disk.
- `--no-sync` skips fsync.
- `--compact-every N` sets how many edits a board keeps before it is snapshotted (default 10,000; 0 keeps all history).
- `--no-reclaim-space` keeps freed space in the SQLite file for reuse instead of shrinking it. It applies when the file is created.
- `--redis redis://...` stores boards in Redis so several servers can share them. Try `docker compose up --build`, then open :8081 and :8082 side by side.
- `/metrics` exposes Prometheus counters, and `/api/rooms/<board>` returns per-board stats.

Tests: `cargo test --workspace`, `cd web && npm test && npx playwright test`.

## Layout

| Path | |
|---|---|
| [`crates/core`](crates/core) | The CRDT document, RGA, stroke encoding, sync protocol. No I/O. |
| [`crates/wasm`](crates/wasm) | wasm-bindgen API the browser uses (edit, render, sync, presence) |
| [`crates/server`](crates/server) | axum WebSocket server, room actors, SQLite / Redis / memory storage |
| [`crates/loadtest`](crates/loadtest) | Load generator and CRDT benchmarks |
| [`web`](web) | React + TypeScript app: canvas, KaTeX, IndexedDB, service worker, Playwright tests |

About 3,000 lines of Rust and 1,100 of TypeScript.

## License

MIT
