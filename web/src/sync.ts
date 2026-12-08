// Connection manager: owns the WASM Board, the WebSocket, reconnects with
// backoff, and keeps a copy of every op in IndexedDB so the board opens
// and stays editable with no network.

import init, { Board } from "./wasm/proofboard_wasm.js";
import wasmUrl from "./wasm/proofboard_wasm_bg.wasm?url";

export type Status = "connecting" | "online" | "offline" | "paused";

let ready: Promise<unknown> | null = null;
export const loadWasm = () => (ready ??= init({ module_or_path: wasmUrl }));

// ---- IndexedDB: one record per board holding its encoded op log.
const DB = "proofboard";
function idb(): Promise<IDBDatabase> {
  return new Promise((res, rej) => {
    const r = indexedDB.open(DB, 1);
    r.onupgradeneeded = () => r.result.createObjectStore("boards");
    r.onsuccess = () => res(r.result);
    r.onerror = () => rej(r.error);
  });
}
async function idbGet(key: string): Promise<Uint8Array | undefined> {
  const db = await idb();
  return new Promise((res, rej) => {
    const q = db.transaction("boards").objectStore("boards").get(key);
    q.onsuccess = () => res(q.result as Uint8Array | undefined);
    q.onerror = () => rej(q.error);
  });
}
async function idbPut(key: string, value: Uint8Array): Promise<void> {
  const db = await idb();
  return new Promise((res, rej) => {
    const t = db.transaction("boards", "readwrite");
    t.objectStore("boards").put(value, key);
    t.oncomplete = () => res();
    t.onerror = () => rej(t.error);
  });
}

function randomSession(): [number, number] {
  const a = new Uint32Array(2);
  crypto.getRandomValues(a);
  return [a[0], a[1]];
}

export type SyncEvents = {
  /** `local`: caused by our own edit (update now, so the UI never lags the user). */
  onChange: (local: boolean) => void;
  onPeers: () => void;
  onStatus: (s: Status) => void;
  onError: (msg: string) => void;
};

export class Sync {
  readonly board: Board;
  status: Status = "connecting";
  private ws: WebSocket | null = null;
  private backoff = 250;
  private timer: number | undefined;
  private saveTimer: number | undefined;
  private paused = false;
  private closed = false;

  constructor(readonly room: string, private name: string, private color: number, private ev: SyncEvents) {
    const [hi, lo] = randomSession();
    this.board = new Board(hi, lo);
  }

  async start() {
    try {
      const saved = await idbGet(this.room);
      if (saved) this.board.load(saved);
      this.ev.onChange(true);
    } catch (e) {
      console.warn("could not read local copy", e);
    }
    window.addEventListener("online", this.reconnectNow);
    this.connect();
  }

  stop() {
    this.closed = true;
    window.removeEventListener("online", this.reconnectNow);
    clearTimeout(this.timer);
    this.ws?.close();
    this.saveNow();
  }

  /** Simulate going offline (and back) without touching the network. */
  setPaused(p: boolean) {
    this.paused = p;
    if (p) {
      this.ws?.close();
      this.setStatus("paused");
    } else this.reconnectNow();
  }

  private reconnectNow = () => {
    if (this.paused || this.closed) return;
    clearTimeout(this.timer);
    this.backoff = 250;
    if (!this.ws) this.connect();
  };

  private setStatus(s: Status) {
    this.status = s;
    this.ev.onStatus(s);
  }

  private connect() {
    if (this.paused || this.closed) return;
    this.setStatus("connecting");
    const proto = location.protocol === "https:" ? "wss" : "ws";
    const ws = new WebSocket(`${proto}://${location.host}/ws/${encodeURIComponent(this.room)}`);
    ws.binaryType = "arraybuffer";
    this.ws = ws;
    ws.onopen = () => ws.send(this.board.hello(this.name, this.color));
    ws.onmessage = (m) => {
      const ev = JSON.parse(this.board.receive(new Uint8Array(m.data as ArrayBuffer))) as { changed: boolean; peers: boolean; error?: string };
      if (this.board.is_online() && this.status !== "online") {
        this.backoff = 250;
        this.setStatus("online");
      }
      this.flush();
      if (ev.changed) {
        this.scheduleSave();
        this.ev.onChange(false);
      }
      if (ev.peers) this.ev.onPeers();
      if (ev.error) this.ev.onError(ev.error);
      this.ev.onStatus(this.status); // unsynced count may have changed
    };
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.board.disconnected();
      this.ev.onPeers();
      if (this.paused || this.closed) return;
      this.setStatus("offline");
      // Exponential backoff with jitter so a restarted server isn't stampeded.
      const wait = this.backoff * (0.5 + Math.random());
      this.backoff = Math.min(this.backoff * 2, 10_000);
      this.timer = window.setTimeout(() => this.connect(), wait);
    };
  }

  /** Send queued messages. Call after every local edit. */
  flush() {
    const ws = this.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    let m: Uint8Array | undefined;
    while ((m = this.board.next_outgoing())) ws.send(m);
  }

  /** After a local edit: send it, save it, re-render. */
  local() {
    this.flush();
    this.scheduleSave();
    this.ev.onChange(true);
    this.ev.onStatus(this.status);
  }

  presence(cursor: { x: number; y: number } | null, drawing: { ox: number; oy: number; pts: number[] } | null) {
    this.board.set_presence(!!cursor, cursor?.x ?? 0, cursor?.y ?? 0, drawing?.ox ?? 0, drawing?.oy ?? 0, new Float32Array(drawing?.pts ?? []));
    this.flush();
  }

  rename(name: string, color: number) {
    this.name = name;
    this.color = color;
    if (this.ws) {
      this.ws.close(); // reconnect announces the new name
    }
  }

  private scheduleSave() {
    clearTimeout(this.saveTimer);
    this.saveTimer = window.setTimeout(() => this.saveNow(), 300);
  }

  private saveNow() {
    idbPut(this.room, this.board.save()).catch((e) => console.warn("could not save local copy", e));
  }
}
