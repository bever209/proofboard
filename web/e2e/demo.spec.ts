// Records the README demo: DEMO=1 npx playwright test demo, then scripts/make-demo-gif.sh
// Two users side by side: live ink, LaTeX, then one goes offline and merges back.
import { expect, test, type Page } from "@playwright/test";
import { mkdirSync, writeFileSync } from "node:fs";

test.skip(!process.env.DEMO, "only when recording the README demo");
test.setTimeout(120_000);

const size = { width: 760, height: 520 };

async function stroke(p: Page, pts: [number, number][], stepMs = 12) {
  await p.mouse.move(...pts[0]);
  await p.mouse.down();
  for (let i = 1; i < pts.length; i++) {
    const [x0, y0] = pts[i - 1], [x1, y1] = pts[i];
    for (let s = 1; s <= 8; s++) {
      await p.mouse.move(x0 + ((x1 - x0) * s) / 8, y0 + ((y1 - y0) * s) / 8);
      await p.waitForTimeout(stepMs);
    }
  }
  await p.mouse.up();
}

async function tex(p: Page, x: number, y: number, src: string) {
  await p.keyboard.press("t");
  await p.mouse.click(x, y);
  await p.keyboard.type(src, { delay: 55 });
  await p.keyboard.press("Escape");
  await p.keyboard.press("p");
}

test("readme demo", async ({ browser }) => {
  const room = "demo-" + Date.now();
  const mk = async (name: string, color: number) => {
    const ctx = await browser.newContext({ viewport: size });
    await ctx.addInitScript(([n, c]) => {
      localStorage.setItem("proofboard.name", n as string);
      localStorage.setItem("proofboard.color", String(c));
    }, [name, color]);
    return ctx.newPage();
  };
  const [a, b] = await Promise.all([mk("Curious Noether", 0x2f80ed), mk("Witty Ramanujan", 0xd64545)]);
  await Promise.all([a.goto(`/b/${room}`), b.goto(`/b/${room}`)]);
  for (const p of [a, b]) await expect(p.getByTestId("status")).toContainText("Saved");
  // Capture frames from both pages while the scene plays.
  const dir = "../docs/img/demo-raw";
  mkdirSync(dir, { recursive: true });
  let done = false;
  const t0 = Date.now();
  const capture = async (p: Page, tag: string) => {
    let i = 0;
    while (!done) {
      const buf = await p.screenshot({ type: "jpeg", quality: 85 });
      writeFileSync(`${dir}/${tag}_${String(i++).padStart(4, "0")}.jpg`, buf);
    }
    writeFileSync(`${dir}/${tag}.fps`, String(i / ((Date.now() - t0) / 1000)));
  };
  const loops = [capture(a, "a"), capture(b, "b")];
  await a.waitForTimeout(600);

  // 1. Noether draws a right triangle; Ramanujan sees the ink as it is drawn.
  await stroke(a, [[140, 380], [380, 380], [140, 200], [140, 380]]);
  await stroke(a, [[140, 360], [160, 360], [160, 380]], 6);
  // 2. Ramanujan writes the theorem; it renders for both.
  await b.getByRole("button", { name: "Ink #d64545" }).click();
  await tex(b, 420, 240, "a^2 + b^2 = c^2");
  await a.waitForTimeout(500);
  // 3. Noether goes offline and keeps working; Ramanujan keeps working too.
  await a.getByTestId("status").click();
  await tex(a, 230, 420, "a");
  await tex(a, 95, 290, "b");
  await tex(b, 420, 330, "\\sum_{n\\ge1} \\frac{1}{n^2} = \\frac{\\pi^2}{6}");
  await a.waitForTimeout(700);
  // 4. Back online: both sets of edits merge, nothing lost.
  await a.getByTestId("status").click();
  await expect(a.getByTestId("status")).toContainText("Saved");
  await expect.poll(async () => b.evaluate(() => (window as any).__pb.elements().length)).toBe(6);
  await a.waitForTimeout(1800);
  done = true;
  await Promise.all(loops);
  await Promise.all([a.context().close(), b.context().close()]);
});
