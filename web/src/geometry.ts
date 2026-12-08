// Pure helpers for strokes, text diffs and the camera. No DOM, so they are unit-tested.

export type StrokeEl = { kind: "stroke"; id: string; x: number; y: number; color: number; width: number; pts: number[] };
export type TextEl = { kind: "text"; id: string; x: number; y: number; text: string };
export type El = StrokeEl | TextEl;

export type Camera = { x: number; y: number; zoom: number };

export const toWorld = (c: Camera, sx: number, sy: number) => ({ x: (sx - c.x) / c.zoom, y: (sy - c.y) / c.zoom });
export const toScreen = (c: Camera, wx: number, wy: number) => ({ x: wx * c.zoom + c.x, y: wy * c.zoom + c.y });

/** Zoom by `factor` keeping the world point under (sx, sy) fixed. */
export function zoomAt(c: Camera, sx: number, sy: number, factor: number): Camera {
  const zoom = Math.min(8, Math.max(0.1, c.zoom * factor));
  const k = zoom / c.zoom;
  return { zoom, x: sx - (sx - c.x) * k, y: sy - (sy - c.y) * k };
}

export function distToSegment(px: number, py: number, ax: number, ay: number, bx: number, by: number): number {
  const dx = bx - ax, dy = by - ay;
  const len2 = dx * dx + dy * dy;
  let t = len2 === 0 ? 0 : ((px - ax) * dx + (py - ay) * dy) / len2;
  t = Math.max(0, Math.min(1, t));
  return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
}

/** Is world point (px, py) within `tol` of the stroke's ink? */
export function hitStroke(s: StrokeEl, px: number, py: number, tol: number): boolean {
  const r = tol + s.width / 2;
  const p = s.pts;
  if (p.length === 2) return Math.hypot(px - (s.x + p[0]), py - (s.y + p[1])) <= r;
  for (let i = 0; i + 3 < p.length; i += 2) {
    if (distToSegment(px, py, s.x + p[i], s.y + p[i + 1], s.x + p[i + 2], s.y + p[i + 3]) <= r) return true;
  }
  return false;
}

/** Topmost stroke under the point, if any. */
export function strokeAt(els: El[], px: number, py: number, tol: number): StrokeEl | undefined {
  for (let i = els.length - 1; i >= 0; i--) {
    const e = els[i];
    if (e.kind === "stroke" && hitStroke(e, px, py, tol)) return e;
  }
  return undefined;
}

/**
 * The single edit that turns `before` into `after`, in code points (what
 * the CRDT indexes by). Text fields report one contiguous change per input
 * event, so common prefix + common suffix recovers it exactly.
 */
export function diffText(before: string, after: string): { index: number; remove: number; insert: string } | null {
  const a = Array.from(before), b = Array.from(after);
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let ea = a.length, eb = b.length;
  while (ea > start && eb > start && a[ea - 1] === b[eb - 1]) {
    ea--;
    eb--;
  }
  if (start === ea && start === eb) return null;
  return { index: start, remove: ea - start, insert: b.slice(start, eb).join("") };
}

/** Drop points closer than `min` to the last kept one (pointer events are dense). */
export function simplify(pts: number[], min: number): number[] {
  if (pts.length <= 4) return pts.slice();
  const out = [pts[0], pts[1]];
  for (let i = 2; i < pts.length - 2; i += 2) {
    if (Math.hypot(pts[i] - out[out.length - 2], pts[i + 1] - out[out.length - 1]) >= min) out.push(pts[i], pts[i + 1]);
  }
  out.push(pts[pts.length - 2], pts[pts.length - 1]);
  return out;
}

export const hex = (c: number) => "#" + c.toString(16).padStart(6, "0");
