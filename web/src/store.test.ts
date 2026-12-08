import { describe, expect, it } from "vitest";
import type { El } from "./geometry";
import { ElementStore, idCmp, strokeBounds, type Changes } from "./store";

const stroke = (id: string, x = 0): El => ({ kind: "stroke", id, x, y: 0, color: 0, width: 2, pts: [0, 0, 4, 2] });
const text = (id: string, t = "x"): El => ({ kind: "text", id, x: 0, y: 0, text: t });

describe("idCmp", () => {
  it("orders by lamport, then replica, numerically", () => {
    expect(idCmp("9@a", "10@a")).toBeLessThan(0); // not string order
    expect(idCmp("5@ff", "5@100")).toBeLessThan(0); // hex, not lexicographic
    expect(idCmp("5@1", "5@1")).toBe(0);
  });
});

describe("ElementStore", () => {
  it("matches a naive full rebuild under random changes", () => {
    let seed = 42;
    const rnd = (n: number) => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) % n);
    const s = new ElementStore();
    const truth = new Map<string, El>();
    for (let step = 0; step < 3000; step++) {
      const c: Changes = { full: false, upsert: [], remove: [] };
      const k = rnd(4) + 1;
      for (let i = 0; i < k; i++) {
        const id = `${rnd(60)}@${rnd(4).toString(16)}`;
        if (rnd(4) === 0) {
          c.remove.push(id);
          truth.delete(id);
        } else {
          const e = rnd(3) === 0 ? text(id, String(step)) : stroke(id, step);
          c.upsert.push(e);
          truth.set(id, e);
        }
      }
      // Upserts after removes, as the board sends them; dedupe within a change.
      c.remove = c.remove.filter((id) => !c.upsert.some((e) => e.id === id));
      for (const id of c.remove) truth.delete(id);
      s.apply(c);
      const want = [...truth.values()].sort((a, b) => idCmp(a.id, b.id));
      expect(s.list()).toEqual(want);
    }
  });

  it("asks for a rebuild only when ink below the top changes", () => {
    const s = new ElementStore();
    expect(s.apply({ full: true, upsert: [stroke("1@a"), stroke("2@a")], remove: [] }).rebuild).toBe(true);
    const top = s.apply({ full: false, upsert: [stroke("3@a")], remove: [] });
    expect(top).toEqual({ rebuild: false, appended: [stroke("3@a")] });
    expect(s.apply({ full: false, upsert: [stroke("0@a")], remove: [] }).rebuild).toBe(true); // below others
    expect(s.apply({ full: false, upsert: [stroke("2@a", 9)], remove: [] }).rebuild).toBe(true); // moved
    expect(s.apply({ full: false, upsert: [], remove: ["1@a"] }).rebuild).toBe(true);
    expect(s.apply({ full: false, upsert: [text("4@a")], remove: [] })).toEqual({ rebuild: false, appended: [] });
    expect(s.apply({ full: false, upsert: [text("4@a", "edited")], remove: ["4@a"] }).rebuild).toBe(false);
  });

  it("computes stroke bounds including line width", () => {
    expect(strokeBounds({ kind: "stroke", id: "1@a", x: 10, y: 20, color: 0, width: 4, pts: [0, 0, 5, -3] })).toEqual([8, 15, 17, 22]);
  });
});
