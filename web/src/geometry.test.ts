import { describe, expect, it } from "vitest";
import { diffText, hitStroke, simplify, strokeAt, toScreen, toWorld, zoomAt, type El, type StrokeEl } from "./geometry";

const stroke = (id: string, pts: number[], x = 0, y = 0): StrokeEl => ({ kind: "stroke", id, x, y, color: 0, width: 2, pts });

describe("diffText", () => {
  it("finds inserts, deletes and replacements", () => {
    expect(diffText("x^2", "x^{2}")).toEqual({ index: 2, remove: 1, insert: "{2}" }); // one contiguous replacement
    expect(diffText("x2", "x^2")).toEqual({ index: 1, remove: 0, insert: "^" });
    expect(diffText("abc", "ac")).toEqual({ index: 1, remove: 1, insert: "" });
    expect(diffText("\\alpha", "\\beta")).toEqual({ index: 1, remove: 4, insert: "bet" });
    expect(diffText("same", "same")).toBeNull();
  });

  it("counts code points, not UTF-16 units", () => {
    // 𝔽 is two UTF-16 units but one code point; the CRDT indexes code points.
    expect(diffText("𝔽_p", "𝔽_{p}")).toEqual({ index: 2, remove: 1, insert: "{p}" });
  });

  it("reconstructs the target when applied", () => {
    const cases: [string, string][] = [["", "abc"], ["abc", ""], ["aaa", "aaaa"], ["x+y", "x-y"], ["∫f", "∮f dx"]];
    for (const [a, b] of cases) {
      const d = diffText(a, b)!;
      const cp = Array.from(a);
      cp.splice(d.index, d.remove, ...Array.from(d.insert));
      expect(cp.join("")).toBe(b);
    }
  });
});

describe("hit testing", () => {
  const s = stroke("s", [0, 0, 100, 0], 10, 10);
  it("hits near the segment and misses far from it", () => {
    expect(hitStroke(s, 60, 13, 2)).toBe(true);
    expect(hitStroke(s, 60, 30, 2)).toBe(false);
    expect(hitStroke(s, 200, 10, 2)).toBe(false);
  });
  it("returns the topmost stroke", () => {
    const els: El[] = [stroke("under", [0, 0, 10, 10]), stroke("over", [0, 10, 10, 0])];
    expect(strokeAt(els, 5, 5, 1)?.id).toBe("over");
  });
  it("handles single-point dots", () => {
    expect(hitStroke(stroke("d", [0, 0], 5, 5), 6, 6, 1)).toBe(true);
  });
});

describe("camera", () => {
  it("zooming keeps the point under the cursor fixed", () => {
    const c = { x: 30, y: -20, zoom: 1.5 };
    const before = toWorld(c, 400, 300);
    const z = zoomAt(c, 400, 300, 2);
    const after = toWorld(z, 400, 300);
    expect(after.x).toBeCloseTo(before.x);
    expect(after.y).toBeCloseTo(before.y);
    const back = toScreen(z, after.x, after.y);
    expect(back.x).toBeCloseTo(400);
  });
});

describe("simplify", () => {
  it("keeps endpoints and drops dense points", () => {
    const pts = [0, 0, 0.1, 0, 0.2, 0, 5, 0, 5.1, 0, 10, 0];
    expect(simplify(pts, 1)).toEqual([0, 0, 5, 0, 10, 0]);
  });
});
