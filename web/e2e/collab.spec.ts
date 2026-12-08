// Two real browsers on one board: every interaction goes through the
// mouse and keyboard, the WebSocket, the Rust server and back.
import { expect, test, type Browser, type Page } from "@playwright/test";

type El = { kind: string; id: string; x: number; y: number; text?: string };
// Empty until the app (and its WebAssembly) has loaded, e.g. right after a reload.
const els = (p: Page) => p.evaluate(() => ((window as any).__pb?.elements() ?? []) as El[]);
const status = (p: Page) => p.getByTestId("status");

async function openBoard(browser: Browser, room: string) {
  const ctx = await browser.newContext(); // separate storage = separate user
  const page = await ctx.newPage();
  await page.goto(`/b/${room}`);
  await expect(status(page)).toContainText("Saved");
  return page;
}

async function drawStroke(p: Page, x: number, y: number, dx = 120, dy = 40) {
  await p.mouse.move(x, y);
  await p.mouse.down();
  for (let i = 1; i <= 8; i++) await p.mouse.move(x + (dx * i) / 8, y + (dy * Math.sin(i)) / 2);
  await p.mouse.up();
}

const room = () => `e2e-${Math.random().toString(36).slice(2, 10)}`;

test("strokes and LaTeX appear for the other user", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  const b = await openBoard(browser, r);

  await drawStroke(a, 200, 300);
  await expect.poll(async () => (await els(b)).filter((e) => e.kind === "stroke").length).toBe(1);

  await a.keyboard.press("t");
  await a.mouse.click(500, 400);
  await a.keyboard.type("\\frac{a}{b} + \\sqrt{2}");
  await a.keyboard.press("Escape");
  // B sees it rendered by KaTeX, not as source.
  await expect(b.getByTestId("tex").locator(".katex .mfrac")).toBeVisible();
  await expect(b.getByTestId("tex").locator(".katex .sqrt")).toBeVisible();
  expect(await els(b)).toEqual(await els(a));
});

test("both users typing in the same box converge", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  const b = await openBoard(browser, r);
  await a.keyboard.press("t");
  await a.mouse.click(400, 300);
  await a.keyboard.type("x");
  await a.keyboard.press("Escape");
  await expect.poll(async () => (await els(b)).find((e) => e.kind === "text")?.text).toBe("x");

  // Both open the box and type at the same time.
  await a.getByTestId("tex").dblclick();
  await b.getByTestId("tex").dblclick();
  await a.keyboard.press("End");
  await b.keyboard.press("Home");
  await Promise.all([a.keyboard.type("^2 + y^2", { delay: 15 }), b.keyboard.type("r^2 = ", { delay: 15 })]);
  const want = "r^2 = x^2 + y^2";
  await expect.poll(async () => (await els(a)).find((e) => e.kind === "text")?.text).toBe(want);
  await expect.poll(async () => (await els(b)).find((e) => e.kind === "text")?.text).toBe(want);
});

test("edits made offline sync when the connection returns", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  const b = await openBoard(browser, r);
  await status(a).click(); // pause sync: work offline
  await expect(status(a)).toContainText("Offline");

  await drawStroke(a, 150, 200);
  await drawStroke(a, 150, 300);
  await drawStroke(b, 600, 500);
  await expect(status(a)).toContainText("2 unsynced");
  expect((await els(b)).length).toBe(1);

  await status(a).click(); // reconnect
  await expect(status(a)).toContainText("Saved");
  await expect.poll(async () => (await els(a)).length).toBe(3);
  await expect.poll(async () => (await els(b)).length).toBe(3);
  expect(await els(b)).toEqual(await els(a));
});

test("the board survives a reload from the local copy", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  await status(a).click(); // offline, so the server never sees these
  await drawStroke(a, 300, 300);
  await a.keyboard.press("t");
  await a.mouse.click(500, 500);
  await a.keyboard.type("e^{i\\pi}+1=0");
  await a.keyboard.press("Escape");
  await a.waitForTimeout(500); // IndexedDB save is debounced
  await a.reload();
  await expect(status(a)).toContainText("Saved");
  await expect.poll(async () => (await els(a)).length).toBe(2);
  // Now online: a second user receives what was only ever stored locally.
  const b = await openBoard(browser, r);
  await expect.poll(async () => (await els(b)).length).toBe(2);
});

test("undo, redo, erase and move propagate", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  const b = await openBoard(browser, r);
  await drawStroke(a, 200, 200);
  await expect.poll(async () => (await els(b)).length).toBe(1);
  await a.keyboard.press("ControlOrMeta+z");
  await expect.poll(async () => (await els(b)).length).toBe(0);
  await a.keyboard.press("ControlOrMeta+Shift+z");
  await expect.poll(async () => (await els(b)).length).toBe(1);

  // Move it with the select tool.
  const before = (await els(b))[0];
  await a.keyboard.press("v");
  await a.mouse.move(200, 200);
  await a.mouse.down();
  await a.mouse.move(300, 260, { steps: 5 });
  await a.mouse.up();
  await expect.poll(async () => Math.round((await els(b))[0].x - before.x)).toBe(100);

  // B erases it.
  await b.keyboard.press("e");
  await b.mouse.move(300, 260);
  await b.mouse.down();
  await b.mouse.move(305, 262);
  await b.mouse.up();
  await expect.poll(async () => (await els(a)).length).toBe(0);
});

test("other users' cursors and names show up", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  const b = await openBoard(browser, r);
  await a.mouse.move(400, 400);
  await a.mouse.move(420, 410);
  const name = await a.locator(".avatar.me").getAttribute("title");
  await expect(b.locator(".cursor span")).toHaveText(name!.replace(" (you)", ""));
});

test("a late joiner and an offline user catch up after the server compacts", async ({ browser }) => {
  const r = room();
  const a = await openBoard(browser, r);
  const b = await openBoard(browser, r);
  await status(b).click(); // B goes offline and draws
  await drawStroke(b, 900, 600, 60, 20);
  // A draws enough that the server snapshots and drops its history (every 50 ops).
  for (let i = 0; i < 60; i++) await drawStroke(a, 40 + (i % 12) * 60, 100 + Math.floor(i / 12) * 60, 40, 10);
  await expect(status(a)).toContainText("Saved");
  // C was never here: it joins from the snapshot.
  const c = await openBoard(browser, r);
  await expect.poll(async () => (await els(c)).length).toBe(60);
  // B's edits predate the snapshot's history: it rebases and uploads.
  await status(b).click();
  await expect(status(b)).toContainText("Saved");
  for (const p of [a, b, c]) await expect.poll(async () => (await els(p)).length).toBe(61);
  expect(await els(c)).toEqual(await els(a));
  expect(await els(b)).toEqual(await els(a));
});
