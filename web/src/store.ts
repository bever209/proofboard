// The UI's copy of the board, updated incrementally from Board.take_changes().
// Pure logic (no DOM) so it is unit-tested.

import type { El, StrokeEl } from "./geometry";

export type Changes = { full: boolean; upsert: El[]; remove: string[] };

/** Compare ids "lamport@replicahex" in the board's z-order. */
export function idCmp(a: string, b: string): number {
  const i = a.indexOf("@"), j = b.indexOf("@");
  const la = Number(a.slice(0, i)), lb = Number(b.slice(0, j));
  if (la !== lb) return la - lb;
  const ra = a.slice(i + 1).padStart(16, "0"), rb = b.slice(j + 1).padStart(16, "0");
  return ra < rb ? -1 : ra > rb ? 1 : 0;
}

/** What the ink layer must do after a change. */
export type InkUpdate = { rebuild: boolean; appended: StrokeEl[] };

export class ElementStore {
  private byId = new Map<string, El>();
  private order: string[] = []; // sorted by idCmp

  private index(id: string): number {
    let lo = 0, hi = this.order.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (idCmp(this.order[mid], id) < 0) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }

  /**
   * Apply changes. New strokes that land on top of everything can simply be
   * drawn over the cached ink; anything else that touches ink (a removal, a
   * move, a stroke inserted below others) needs the cache rebuilt. Text
   * boxes are DOM, so they never affect the ink layer.
   */
  apply(c: Changes): InkUpdate {
    const out: InkUpdate = { rebuild: c.full, appended: [] };
    if (c.full) {
      this.byId.clear();
      this.order = [];
    }
    for (const id of c.remove) {
      const e = this.byId.get(id);
      if (!e) continue;
      this.byId.delete(id);
      this.order.splice(this.index(id), 1);
      if (e.kind === "stroke") out.rebuild = true;
    }
    for (const e of c.upsert) {
      const had = this.byId.get(e.id);
      this.byId.set(e.id, e);
      if (had) {
        if (e.kind === "stroke") out.rebuild = true;
        continue;
      }
      const at = this.index(e.id);
      this.order.splice(at, 0, e.id);
      if (e.kind === "stroke") {
        if (at === this.order.length - 1) out.appended.push(e);
        else out.rebuild = true;
      }
    }
    if (out.rebuild) out.appended = [];
    return out;
  }

  list(): El[] {
    return this.order.map((id) => this.byId.get(id)!);
  }

  get size(): number {
    return this.order.length;
  }
}

const boundsCache = new WeakMap<StrokeEl, [number, number, number, number]>();

/** World-space bounding box of a stroke's ink (computed once per element object). */
export function strokeBounds(s: StrokeEl): [number, number, number, number] {
  let b = boundsCache.get(s);
  if (!b) {
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    for (let i = 0; i < s.pts.length; i += 2) {
      const x = s.x + s.pts[i], y = s.y + s.pts[i + 1];
      if (x < x0) x0 = x;
      if (x > x1) x1 = x;
      if (y < y0) y0 = y;
      if (y > y1) y1 = y;
    }
    const r = s.width / 2;
    b = [x0 - r, y0 - r, x1 + r, y1 + r];
    boundsCache.set(s, b);
  }
  return b;
}
