// Generates docs/img/board.png for the README: SHOT=1 npx playwright test screenshot
import { expect, test, type Page } from "@playwright/test";

test.skip(!process.env.SHOT, "only when generating the README screenshot");

async function path(p: Page, pts: [number, number][], release = true) {
  await p.mouse.move(...pts[0]);
  await p.mouse.down();
  for (let i = 1; i < pts.length; i++) {
    const [x0, y0] = pts[i - 1], [x1, y1] = pts[i];
    for (let s = 1; s <= 10; s++) await p.mouse.move(x0 + ((x1 - x0) * s) / 10, y0 + ((y1 - y0) * s) / 10);
  }
  if (release) await p.mouse.up();
}

async function tex(p: Page, x: number, y: number, src: string) {
  await p.keyboard.press("t");
  await p.mouse.click(x, y);
  await p.keyboard.type(src);
  await p.keyboard.press("Escape");
  await p.keyboard.press("p");
}

test("readme screenshot", async ({ browser }) => {
  const room = "readme-" + Date.now();
  const a = await (await browser.newContext({ viewport: { width: 1400, height: 820 }, deviceScaleFactor: 2 })).newPage();
  const b = await (await browser.newContext({ viewport: { width: 1400, height: 820 } })).newPage();
  await a.addInitScript(() => {
    localStorage.setItem("proofboard.name", "Curious Noether");
    localStorage.setItem("proofboard.color", String(0x2f80ed));
  });
  await b.addInitScript(() => {
    localStorage.setItem("proofboard.name", "Witty Ramanujan");
    localStorage.setItem("proofboard.color", String(0xd64545));
  });
  for (const p of [a, b]) {
    await p.goto(`/b/${room}`);
    await expect(p.getByTestId("status")).toContainText("Saved");
  }
  // A: a right triangle and the theorem.
  await path(a, [[260, 560], [560, 560], [260, 330], [260, 560]]);
  await path(a, [[260, 535], [285, 535], [285, 560]]);
  await tex(a, 380, 590, "a");
  await tex(a, 200, 430, "b");
  await tex(a, 420, 400, "c");
  await tex(a, 640, 300, "a^2 + b^2 = c^2");
  // B: the proof sketch, in red.
  await b.getByRole("button", { name: "Ink #d64545" }).click();
  await tex(b, 640, 420, "(a+b)^2 = 4\\cdot\\tfrac{1}{2}ab + c^2");
  await tex(b, 640, 520, "\\Rightarrow\\; a^2 + 2ab + b^2 = 2ab + c^2 \\quad\\blacksquare");
  await path(b, [[630, 360], [1160, 360]]);
  // B is mid-stroke, circling the result, when A takes the screenshot.
  const ring: [number, number][] = [];
  for (let i = 0; i <= 26; i++) {
    const t = (i / 32) * Math.PI * 2;
    ring.push([800 + 190 * Math.cos(t), 320 + 52 * Math.sin(t)]);
  }
  await path(b, ring, false);
  await a.waitForTimeout(400);
  await expect(a.locator(".cursor span")).toHaveText("Witty Ramanujan");
  await a.screenshot({ path: "../docs/img/board.png" });
  await b.mouse.up();
});
