// Large-board benchmark: PERF=1 npx playwright test largeboard
// B watches a board with N strokes while A adds one stroke at a time;
// we record how long B spends turning each change into a frame.
import { expect, test } from "@playwright/test";

test.skip(!process.env.PERF, "benchmark only");
test.setTimeout(240_000);

for (const n of [1000, 5000, 20000]) {
  test(`one remote stroke on a ${n}-stroke board`, async ({ browser }) => {
    const room = `perf-${n}-${Date.now()}`;
    const a = await (await browser.newContext()).newPage();
    const b = await (await browser.newContext()).newPage();
    for (const p of [a, b]) {
      await p.goto(`/b/${room}`);
      await expect(p.getByTestId("status")).toContainText("Saved");
    }
    for (let done = 0; done < n; done += 1000) await a.evaluate(() => (window as any).__pb.bulk(1000));
    await expect.poll(async () => b.evaluate(() => (window as any).__pb.stats().elements), { timeout: 120_000 }).toBe(n);
    await b.evaluate(() => {
      const p = (window as any).__pb.perf();
      p.sync.length = 0;
      p.draw.length = 0;
    });
    for (let i = 0; i < 30; i++) {
      await a.evaluate(() => (window as any).__pb.bulk(1));
      await expect.poll(async () => b.evaluate(() => (window as any).__pb.stats().elements)).toBe(n + i + 1);
      await b.waitForTimeout(30);
    }
    // Panning: every frame redraws the cache, but only strokes on screen.
    const perfNow = await b.evaluate(() => (window as any).__pb.perf());
    const pan = await b.evaluate(async () => {
      const p = (window as any).__pb.perf();
      const before = p.draw.length;
      const canvas = document.querySelector("canvas")!;
      for (let i = 0; i < 40; i++) {
        canvas.dispatchEvent(new WheelEvent("wheel", { deltaX: 15, deltaY: 10, bubbles: true }));
        await new Promise((r) => requestAnimationFrame(() => r(null)));
      }
      return p.draw.slice(before);
    });
    const p = perfNow;
    const med = (v: number[]) => [...v].sort((x, y) => x - y)[Math.floor(v.length / 2)];
    const p95 = (v: number[]) => [...v].sort((x, y) => x - y)[Math.floor(v.length * 0.95)];
    console.log(JSON.stringify({ strokes: n, sync_median_ms: med(p.sync), sync_p95_ms: p95(p.sync), draw_median_ms: med(p.draw), draw_p95_ms: p95(p.draw), pan_frame_median_ms: med(pan), pan_frame_p95_ms: p95(pan), samples: p.sync.length }));
  });
}
