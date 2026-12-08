import katex from "katex";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { diffText, hex, simplify, strokeAt, toScreen, toWorld, zoomAt, type Camera, type El, type StrokeEl, type TextEl } from "./geometry";
import { ElementStore, strokeBounds } from "./store";
import { Sync, type Status } from "./sync";

type Tool = "pen" | "eraser" | "text" | "select" | "hand";
type Action = { t: "create" | "hide"; id: string } | { t: "move"; id: string; from: [number, number]; to: [number, number] };
type Peer = { session: string; name: string; color: number; cursor: [number, number] | null; drawing: [number, number, number[]] | null };

export const INKS = [0x1f2933, 0xd64545, 0x2f80ed, 0x2e9d5b, 0xc27c0e, 0x7b4fd6];
const WIDTHS = [2, 4, 8];
const TOOLS: { id: Tool; key: string; label: string; icon: string }[] = [
  { id: "pen", key: "p", label: "Pen", icon: "M4 20l4-1 11-11-3-3L5 16l-1 4z" },
  { id: "eraser", key: "e", label: "Eraser", icon: "M7 21h10M5 15l7-7 5 5-7 7H7l-2-2a1.5 1.5 0 010-2z" },
  { id: "text", key: "t", label: "LaTeX text", icon: "M5 6V4h14v2M12 4v16M9 20h6" },
  { id: "select", key: "v", label: "Select and move", icon: "M5 3l14 8-6 1.5L10 19z" },
  { id: "hand", key: "h", label: "Pan", icon: "M8 12V6a1.5 1.5 0 013 0v5V4.5a1.5 1.5 0 013 0V11V6a1.5 1.5 0 013 0v8a6 6 0 01-6 6h-1a6 6 0 01-5-2.7L3 14a1.5 1.5 0 012.4-1.8L8 15" },
];

function Icon({ d }: { d: string }) {
  return (
    <svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true">
      <path d={d} fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function Latex({ src }: { src: string }) {
  const html = useMemo(() => {
    if (!src.trim()) return "";
    return katex.renderToString(src, { displayMode: true, throwOnError: false, strict: "ignore", trust: false });
  }, [src]);
  if (!html) return <span className="placeholder">LaTeX</span>;
  return <span dangerouslySetInnerHTML={{ __html: html }} />;
}

/** Code point index <-> UTF-16 index (textarea selections are UTF-16; the CRDT counts code points). */
const toCp = (s: string, u16: number) => Array.from(s.slice(0, u16)).length;
const toU16 = (s: string, cp: number) => Array.from(s).slice(0, cp).join("").length;

type TextState = { text: string; ids: string[] };

/**
 * The text field for editing one box. Edits are sent anchored to character
 * ids (after this character, delete these characters), never as positions,
 * so they keep their meaning even if other people's edits reached the board
 * before this field caught up. The caret is anchored to a character id too.
 */
function TextEditor({
  el,
  getState,
  editAt,
  onDone,
}: {
  el: TextEl;
  getState: () => TextState;
  editAt: (after: string | null, del: string[], insert: string) => string | null;
  onDone: () => void;
}) {
  const ref = useRef<HTMLTextAreaElement>(null);
  const shown = useRef<TextState>(getState());
  const setCaret = (ta: HTMLTextAreaElement, cp: number) => {
    const u = toU16(ta.value, cp);
    ta.setSelectionRange(u, u);
  };
  useEffect(() => {
    const ta = ref.current;
    if (!ta) return;
    ta.focus();
    setCaret(ta, shown.current.ids.length);
  }, []);
  // Someone else edited this box: show their change, keep our caret after the same character.
  useLayoutEffect(() => {
    const ta = ref.current;
    if (!ta) return;
    const fresh = getState();
    if (fresh.text === shown.current.text) return;
    const caret = toCp(ta.value, ta.selectionStart);
    const anchor = caret > 0 ? shown.current.ids[caret - 1] : null;
    let at = anchor ? fresh.ids.indexOf(anchor) + 1 : 0;
    if (anchor && at === 0) at = Math.min(caret, fresh.ids.length); // our anchor was deleted
    ta.value = fresh.text;
    setCaret(ta, at);
    shown.current = fresh;
  }, [el.text]); // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <textarea
      ref={ref}
      className="editor"
      defaultValue={shown.current.text}
      spellCheck={false}
      aria-label="LaTeX source"
      onChange={(e) => {
        const ta = e.target;
        const before = shown.current;
        const d = diffText(before.text, ta.value);
        if (!d) return;
        const anchor = d.index > 0 ? before.ids[d.index - 1] : null;
        const last = editAt(anchor, before.ids.slice(d.index, d.index + d.remove), d.insert);
        const fresh = getState();
        const caretAfter = last ?? anchor;
        if (fresh.text !== ta.value) ta.value = fresh.text;
        setCaret(ta, caretAfter ? fresh.ids.indexOf(caretAfter) + 1 : 0);
        shown.current = fresh;
      }}
      onKeyDown={(e) => {
        if (e.key === "Escape" || (e.key === "Enter" && (e.metaKey || e.ctrlKey))) {
          e.preventDefault();
          onDone();
        }
        e.stopPropagation();
      }}
      onBlur={onDone}
      onPointerDown={(e) => e.stopPropagation()}
    />
  );
}

type Ctx = CanvasRenderingContext2D;

/** Draw one stroke path (smoothed with quadratic curves through midpoints). */
function drawPath(ctx: Ctx, x: number, y: number, p: number[], color: string, width: number, alpha = 1) {
  ctx.globalAlpha = alpha;
  ctx.strokeStyle = ctx.fillStyle = color;
  ctx.lineWidth = width;
  ctx.lineCap = ctx.lineJoin = "round";
  if (p.length === 2) {
    ctx.beginPath();
    ctx.arc(x + p[0], y + p[1], width / 2, 0, Math.PI * 2);
    ctx.fill();
    return;
  }
  ctx.beginPath();
  ctx.moveTo(x + p[0], y + p[1]);
  for (let i = 2; i + 2 < p.length; i += 2) {
    const mx = (p[i] + p[i + 2]) / 2, my = (p[i + 1] + p[i + 3]) / 2;
    ctx.quadraticCurveTo(x + p[i], y + p[i + 1], x + mx, y + my);
  }
  ctx.lineTo(x + p[p.length - 2], y + p[p.length - 1]);
  ctx.stroke();
}

/**
 * Finished strokes are drawn into an offscreen canvas and reused across
 * frames. New strokes on top are drawn onto it incrementally; anything else
 * (camera change, resize, removal, move, the stroke being dragged) rebuilds
 * it, drawing only strokes whose bounds intersect the viewport.
 */
type InkLayer = { c: HTMLCanvasElement | null; cam: Camera | null; valid: boolean; exclude: string | null; pending: StrokeEl[] };

/** Timings of the two expensive steps, read by the large-board benchmark. */
const perf = { sync: [] as number[], draw: [] as number[] };
const keep = (a: number[], v: number) => {
  a.push(v);
  if (a.length > 200) a.shift();
};

export function Whiteboard({ room, name, color }: { room: string; name: string; color: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [sync, setSync] = useState<Sync | null>(null);
  const [els, setEls] = useState<El[]>([]);
  const [peers, setPeers] = useState<Peer[]>([]);
  const [status, setStatus] = useState<Status>("connecting");
  const [unsynced, setUnsynced] = useState(0);
  const [tool, setTool] = useState<Tool>("pen");
  const [ink, setInk] = useState(INKS[0]);
  const [width, setWidth] = useState(WIDTHS[1]);
  const [cam, setCam] = useState<Camera>({ x: 0, y: 0, zoom: 1 });
  const [editing, setEditing] = useState<string | null>(null);
  const [drag, setDrag] = useState<{ id: string; dx: number; dy: number } | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const undo = useRef<Action[]>([]);
  const redo = useRef<Action[]>([]);
  const live = useRef<{ ox: number; oy: number; pts: number[] } | null>(null);
  const gesture = useRef<{ kind: "pan" | "move" | "erase"; sx: number; sy: number; cam: Camera; id?: string; from?: [number, number] } | null>(null);
  const lastPresence = useRef(0);
  const frame = useRef(0);
  const store = useRef(new ElementStore());
  const layer = useRef<InkLayer>({ c: null, cam: null, valid: false, exclude: null, pending: [] });
  const pulling = useRef(0);
  const state = useRef({ els, cam, peers, drag });
  state.current = { els, cam, peers, drag };

  // ---- sync lifecycle
  useEffect(() => {
    const s = new Sync(room, name, color, {
      // Coalesce: however many messages arrive, update at most once a frame,
      // and only with what changed.
      // and only with what changed. Our own edits apply immediately.
      onChange: (local) => {
        const pull = () => {
          cancelAnimationFrame(pulling.current);
          pulling.current = 0;
          const t = performance.now();
          const r = store.current.apply(JSON.parse(s.board.take_changes()));
          if (r.rebuild) layer.current.valid = false;
          else layer.current.pending.push(...r.appended);
          setEls(store.current.list());
          keep(perf.sync, performance.now() - t);
        };
        if (local) pull();
        else if (!pulling.current) pulling.current = requestAnimationFrame(pull);
      },
      onPeers: () => setPeers(JSON.parse(s.board.peers_json())),
      onStatus: (st) => {
        setStatus(st);
        setUnsynced(s.board.unsynced());
      },
      onError: (m) => setToast(m),
    });
    setSync(s);
    s.start();
    (window as unknown as { __pb: unknown }).__pb = {
      elements: () => JSON.parse(s.board.elements_json()),
      stats: () => JSON.parse(s.board.stats_json()),
      peers: () => JSON.parse(s.board.peers_json()),
      status: () => s.status,
      pause: (p: boolean) => s.setPaused(p),
      perf: () => perf,
      // Benchmark helper: add n random strokes as local edits.
      bulk: (n: number, pts = 40) => {
        for (let i = 0; i < n; i++) {
          const p = new Float32Array(pts * 2);
          for (let j = 2; j < p.length; j++) p[j] = p[j - 2] + Math.random() * 6 - 3;
          s.board.add_stroke(Math.random() * 3000, Math.random() * 2000, 0x1f2933, 2, p);
        }
        s.local();
      },
    };
    return () => s.stop();
  }, [room]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    sync?.rename(name, color);
  }, [name, color]); // eslint-disable-line react-hooks/exhaustive-deps

  // ---- rendering
  const draw = useCallback(() => {
    frame.current = 0;
    const t0 = performance.now();
    const c = canvas.current;
    if (!c) return;
    const dpr = window.devicePixelRatio || 1;
    const w = c.clientWidth, h = c.clientHeight;
    if (c.width !== Math.round(w * dpr) || c.height !== Math.round(h * dpr)) {
      c.width = Math.round(w * dpr);
      c.height = Math.round(h * dpr);
    }
    const ctx = c.getContext("2d")!;
    const { els, cam, peers, drag } = state.current;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);
    // Dot grid that moves with the board.
    const step = 24 * cam.zoom;
    if (step > 8) {
      ctx.fillStyle = "rgba(31,41,51,0.13)";
      const r = Math.max(0.8, cam.zoom);
      for (let x = ((cam.x % step) + step) % step; x < w; x += step)
        for (let y = ((cam.y % step) + step) % step; y < h; y += step) ctx.fillRect(x, y, r, r);
    }
    // The cached ink layer, rebuilt or extended as needed.
    const L = layer.current;
    if (!L.c) L.c = document.createElement("canvas");
    const exclude = drag?.id ?? null;
    const world = (lctx: Ctx) => lctx.setTransform(dpr * cam.zoom, 0, 0, dpr * cam.zoom, dpr * cam.x, dpr * cam.y);
    if (!L.valid || L.cam !== cam || L.exclude !== exclude || L.c.width !== c.width || L.c.height !== c.height) {
      L.c.width = c.width;
      L.c.height = c.height;
      const lctx = L.c.getContext("2d")!;
      lctx.setTransform(1, 0, 0, 1, 0, 0);
      lctx.clearRect(0, 0, L.c.width, L.c.height);
      world(lctx);
      const v0 = toWorld(cam, 0, 0), v1 = toWorld(cam, w, h);
      for (const e of els) {
        if (e.kind !== "stroke" || e.id === exclude) continue;
        const b = strokeBounds(e);
        if (b[2] < v0.x || b[0] > v1.x || b[3] < v0.y || b[1] > v1.y) continue; // off screen
        drawPath(lctx, e.x, e.y, e.pts, hex(e.color), e.width);
      }
      Object.assign(L, { valid: true, cam, exclude, pending: [] });
    } else if (L.pending.length) {
      const lctx = L.c.getContext("2d")!;
      world(lctx);
      for (const e of L.pending) drawPath(lctx, e.x, e.y, e.pts, hex(e.color), e.width);
      L.pending = [];
    }
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.globalAlpha = 1;
    ctx.drawImage(L.c, 0, 0);
    // Live things on top: the stroke being dragged, others' strokes in progress, ours.
    world(ctx);
    if (drag) {
      const e = els.find((x) => x.id === drag.id);
      if (e && e.kind === "stroke") {
        drawPath(ctx, e.x + drag.dx, e.y + drag.dy, e.pts, hex(e.color), e.width);
        drawPath(ctx, e.x + drag.dx, e.y + drag.dy, e.pts, "#2f80ed", e.width + 6, 0.18);
      }
    }
    for (const p of peers) if (p.drawing) drawPath(ctx, p.drawing[0], p.drawing[1], p.drawing[2], hex(p.color), 3, 0.55);
    const l = live.current;
    if (l && l.pts.length) drawPath(ctx, l.ox, l.oy, l.pts, hex(ink), width);
    ctx.globalAlpha = 1;
    keep(perf.draw, performance.now() - t0);
  }, [ink, width]);

  const requestDraw = useCallback(() => {
    if (!frame.current) frame.current = requestAnimationFrame(draw);
  }, [draw]);
  useEffect(requestDraw, [els, cam, peers, drag, requestDraw]);
  useEffect(() => {
    window.addEventListener("resize", requestDraw);
    return () => window.removeEventListener("resize", requestDraw);
  }, [requestDraw]);

  // ---- edits (all go through the CRDT, then sync.local())
  const record = (a: Action) => {
    undo.current.push(a);
    redo.current = [];
  };
  const apply = (a: Action, dir: "undo" | "redo") => {
    if (!sync) return;
    const b = sync.board;
    if (a.t === "create") b.set_visible(a.id, dir === "redo");
    else if (a.t === "hide") b.set_visible(a.id, dir === "undo");
    else if (a.t === "move") {
      const [x, y] = dir === "undo" ? a.from : a.to;
      b.move_element(a.id, x, y);
    }
    sync.local();
  };
  const doUndo = () => {
    const a = undo.current.pop();
    if (a) {
      apply(a, "undo");
      redo.current.push(a);
    }
  };
  const doRedo = () => {
    const a = redo.current.pop();
    if (a) {
      apply(a, "redo");
      undo.current.push(a);
    }
  };
  const hide = (id: string) => {
    if (!sync) return;
    sync.board.set_visible(id, false);
    record({ t: "hide", id });
    sync.local();
  };
  const finishEditing = () => {
    if (!sync || !editing) return;
    const el = els.find((e) => e.id === editing);
    if (el && el.kind === "text" && !el.text.trim()) sync.board.set_visible(editing, false);
    setEditing(null);
    sync.local();
  };

  // ---- keyboard
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (editing || (e.target as HTMLElement).tagName === "INPUT") return;
      const mod = e.metaKey || e.ctrlKey;
      if (mod && e.key.toLowerCase() === "z") {
        e.preventDefault();
        e.shiftKey ? doRedo() : doUndo();
        return;
      }
      if (mod && e.key.toLowerCase() === "y") {
        e.preventDefault();
        doRedo();
        return;
      }
      if (mod) return;
      const t = TOOLS.find((t) => t.key === e.key.toLowerCase());
      if (t) setTool(t.id);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  // ---- pointer handling
  const world = (e: { clientX: number; clientY: number }) => {
    const r = canvas.current!.getBoundingClientRect();
    return toWorld(cam, e.clientX - r.left, e.clientY - r.top);
  };
  const sendPresence = (p: { x: number; y: number } | null, force = false) => {
    const now = performance.now();
    if (!force && now - lastPresence.current < 40) return;
    lastPresence.current = now;
    sync?.presence(p, live.current);
  };

  const onPointerDown = (e: React.PointerEvent) => {
    if (!sync) return;
    // Stop the browser's default mousedown focus change, which would
    // immediately blur a text box created by this same click.
    e.preventDefault();
    if (editing) finishEditing();
    (e.target as Element).setPointerCapture?.(e.pointerId);
    const p = world(e);
    const t: Tool = e.button === 1 ? "hand" : tool;
    if (t === "hand") {
      gesture.current = { kind: "pan", sx: e.clientX, sy: e.clientY, cam };
    } else if (t === "pen") {
      live.current = { ox: p.x, oy: p.y, pts: [0, 0] };
      requestDraw();
    } else if (t === "eraser") {
      gesture.current = { kind: "erase", sx: e.clientX, sy: e.clientY, cam };
      const hit = strokeAt(els, p.x, p.y, 6 / cam.zoom);
      if (hit) hide(hit.id);
    } else if (t === "text") {
      const id = sync.board.add_text(p.x, p.y, "");
      record({ t: "create", id });
      sync.local();
      setEditing(id);
      setTool("select");
    } else if (t === "select") {
      const hit = strokeAt(els, p.x, p.y, 6 / cam.zoom);
      if (hit) startMove(hit, e);
      else gesture.current = { kind: "pan", sx: e.clientX, sy: e.clientY, cam };
    }
  };

  const startMove = (el: El, e: React.PointerEvent) => {
    gesture.current = { kind: "move", sx: e.clientX, sy: e.clientY, cam, id: el.id, from: [el.x, el.y] };
    setDrag({ id: el.id, dx: 0, dy: 0 });
  };

  const onPointerMove = (e: React.PointerEvent) => {
    const p = world(e);
    const g = gesture.current;
    if (live.current) {
      const l = live.current;
      const nx = p.x - l.ox, ny = p.y - l.oy;
      const n = l.pts.length;
      if (Math.hypot(nx - l.pts[n - 2], ny - l.pts[n - 1]) * cam.zoom >= 1) {
        l.pts.push(nx, ny);
        requestDraw();
      }
    } else if (g?.kind === "pan") {
      setCam({ ...g.cam, x: g.cam.x + e.clientX - g.sx, y: g.cam.y + e.clientY - g.sy });
    } else if (g?.kind === "move") {
      setDrag({ id: g.id!, dx: (e.clientX - g.sx) / cam.zoom, dy: (e.clientY - g.sy) / cam.zoom });
    } else if (g?.kind === "erase") {
      const hit = strokeAt(els, p.x, p.y, 6 / cam.zoom);
      if (hit) hide(hit.id);
    }
    sendPresence(p);
  };

  const onPointerUp = () => {
    if (!sync) return;
    const l = live.current;
    if (l) {
      live.current = null;
      const pts = simplify(l.pts, 0.75 / cam.zoom);
      const id = sync.board.add_stroke(l.ox, l.oy, ink, width, new Float32Array(pts));
      record({ t: "create", id });
      sync.local();
      sendPresence(null, true);
    }
    const g = gesture.current;
    gesture.current = null;
    if (g?.kind === "move" && drag && (drag.dx || drag.dy)) {
      const to: [number, number] = [g.from![0] + drag.dx, g.from![1] + drag.dy];
      sync.board.move_element(g.id!, to[0], to[1]);
      record({ t: "move", id: g.id!, from: g.from!, to });
      sync.local();
    }
    setDrag(null);
  };

  const onWheel = (e: React.WheelEvent) => {
    const r = canvas.current!.getBoundingClientRect();
    if (e.ctrlKey || e.metaKey) setCam(zoomAt(cam, e.clientX - r.left, e.clientY - r.top, Math.exp(-e.deltaY * 0.01)));
    else setCam({ ...cam, x: cam.x - e.deltaX, y: cam.y - e.deltaY });
  };

  const onTextPointerDown = (el: TextEl, e: React.PointerEvent) => {
    if (tool === "hand" || el.id === editing) return;
    e.stopPropagation();
    if (editing) finishEditing();
    if (tool === "eraser") return hide(el.id);
    (e.target as Element).setPointerCapture?.(e.pointerId);
    startMove(el, e);
  };

  const copyLink = async () => {
    try {
      await navigator.clipboard.writeText(location.href);
      setToast("Link copied. Anyone with it can draw here.");
    } catch {
      setToast(location.href);
    }
  };
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 3000);
    return () => clearTimeout(t);
  }, [toast]);

  const statusText =
    status === "online"
      ? unsynced
        ? `Saving ${unsynced}`
        : "Saved"
      : status === "connecting"
        ? "Connecting"
        : status === "paused"
          ? `Offline (paused) · ${unsynced} unsynced`
          : `Offline · ${unsynced} unsynced`;
  const texts = els.filter((e): e is TextEl => e.kind === "text");

  return (
    <div className={`board tool-${tool}`}>
      <canvas
        ref={canvas}
        className="ink"
        data-testid="canvas"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerUp}
        onPointerLeave={() => sendPresence(null, true)}
        onWheel={onWheel}
      />
      <div className="layer" style={{ transform: `translate(${cam.x}px, ${cam.y}px) scale(${cam.zoom})` }}>
        {texts.map((el) => {
          const off = drag?.id === el.id ? drag : { dx: 0, dy: 0 };
          return (
            <div
              key={el.id}
              className={`tex ${editing === el.id ? "editing" : ""} ${drag?.id === el.id ? "dragging" : ""}`}
              data-testid="tex"
              style={{ left: el.x + off.dx, top: el.y + off.dy }}
              onPointerDown={(e) => onTextPointerDown(el, e)}
              onPointerMove={onPointerMove}
              onPointerUp={onPointerUp}
              onDoubleClick={() => setEditing(el.id)}
            >
              {editing === el.id && sync ? (
                <>
                  <TextEditor
                    el={el}
                    getState={() => JSON.parse(sync.board.text_state(el.id))}
                    editAt={(after, del, insert) => {
                      const last = sync.board.edit_text_at(el.id, after ?? undefined, del, insert);
                      sync.local();
                      return last || null;
                    }}
                    onDone={finishEditing}
                  />
                  <div className="preview">
                    <Latex src={el.text} />
                  </div>
                </>
              ) : (
                <Latex src={el.text} />
              )}
            </div>
          );
        })}
      </div>
      {peers.map((p) => {
        if (!p.cursor) return null;
        const s = toScreen(cam, p.cursor[0], p.cursor[1]);
        return (
          <div key={p.session} className="cursor" style={{ transform: `translate(${s.x}px, ${s.y}px)`, color: hex(p.color) }}>
            <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
              <path d="M1 1l5 14 2-6 6-2z" fill="currentColor" stroke="#fff" strokeWidth="1.2" />
            </svg>
            <span style={{ background: hex(p.color) }}>{p.name}</span>
          </div>
        );
      })}

      <header className="bar top">
        <div className="brand" title="Proofboard">
          <img src="/icon.svg" alt="" width="22" height="22" /> Proofboard
        </div>
        <nav className="tools" aria-label="Tools">
          {TOOLS.map((t) => (
            <button key={t.id} className={tool === t.id ? "on" : ""} onClick={() => setTool(t.id)} title={`${t.label} (${t.key.toUpperCase()})`} aria-label={t.label} aria-pressed={tool === t.id}>
              <Icon d={t.icon} />
            </button>
          ))}
          <span className="sep" />
          {INKS.map((c) => (
            <button key={c} className={`swatch ${ink === c ? "on" : ""}`} onClick={() => setInk(c)} aria-label={`Ink ${hex(c)}`} style={{ color: hex(c) }}>
              <span />
            </button>
          ))}
          <span className="sep" />
          {WIDTHS.map((w) => (
            <button key={w} className={`width ${width === w ? "on" : ""}`} onClick={() => setWidth(w)} aria-label={`Width ${w}`}>
              <span style={{ width: w + 2, height: w + 2 }} />
            </button>
          ))}
          <span className="sep" />
          <button onClick={doUndo} title="Undo (Cmd+Z)" aria-label="Undo">
            <Icon d="M9 14L4 9l5-5M4 9h10a6 6 0 010 12h-3" />
          </button>
          <button onClick={doRedo} title="Redo (Shift+Cmd+Z)" aria-label="Redo">
            <Icon d="M15 14l5-5-5-5M20 9H10a6 6 0 000 12h3" />
          </button>
        </nav>
        <div className="right">
          <div className="peers" aria-label="People here">
            {peers.slice(0, 5).map((p) => (
              <span key={p.session} className="avatar" style={{ background: hex(p.color) }} title={p.name}>
                {p.name.split(" ").pop()![0]}
              </span>
            ))}
            <span className="avatar me" style={{ background: hex(color) }} title={`${name} (you)`}>
              {name.split(" ").pop()![0]}
            </span>
          </div>
          <button className={`status ${status}`} data-testid="status" onClick={() => sync?.setPaused(status !== "paused")} title={status === "paused" ? "Reconnect" : "Work offline (pause sync)"}>
            <i /> {statusText}
          </button>
          <button className="share" onClick={copyLink}>
            Share
          </button>
        </div>
      </header>
      <footer className="hint">
        {tool === "text" ? "Click anywhere to add LaTeX. Esc to finish." : "Ctrl/⌘ + scroll to zoom · scroll to pan · double-click math to edit"}
        <span className="zoom">{Math.round(cam.zoom * 100)}%</span>
      </footer>
      {toast && <div className="toast" role="status">{toast}</div>}
    </div>
  );
}

