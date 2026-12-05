#!/usr/bin/env bun
/**
 * Context menus, scoped keys and the lost-engine banner, end to end in headless Chrome
 * against the dev server. The engine is faked in the page (every /api request is answered
 * by this script), so nothing outside the browser is touched.
 *
 *   bun run scripts/e2e-studio-menus.ts
 *
 * REAPER_E2E_CHROME picks the browser, REAPER_E2E_SHOTS the folder for screenshots
 * (default: a fresh one under ~/.cache/reaper-e2e-menus-*).
 */
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { chromium, type Locator, type Page, type Route } from "playwright-core";
import {
  createDemoScreenshotProject,
  createDemoVideoProject,
  DEMO_VIDEO_ID,
} from "../src/lib/presets";
import type { ReaperProject } from "../src/lib/types";

const ROOT = path.resolve(import.meta.dir, "..");
const chrome = process.env.REAPER_E2E_CHROME ?? "/usr/bin/google-chrome-stable";
const shots =
  process.env.REAPER_E2E_SHOTS ??
  fs.mkdtempSync(path.join(os.homedir(), ".cache", "reaper-e2e-menus-"));
fs.mkdirSync(shots, { recursive: true });
if (!fs.existsSync(chrome)) throw new Error(`missing ${chrome}`);

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.once("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address() as net.AddressInfo;
      srv.close(() => resolve(port));
    });
  });
}

const port = await freePort();
const vite = spawn(
  "nice",
  ["-n", "10", "bunx", "vite", "--port", String(port), "--strictPort", "--host", "127.0.0.1"],
  { cwd: ROOT, stdio: ["ignore", "pipe", "pipe"], env: { ...process.env, BROWSER: "none" } },
);
let viteLog = "";
vite.stdout.on("data", (d) => (viteLog += d));
vite.stderr.on("data", (d) => (viteLog += d));
const origin = `http://127.0.0.1:${port}`;

async function waitForServer() {
  const until = Date.now() + 60_000;
  while (Date.now() < until) {
    try {
      if ((await fetch(origin)).ok) return;
    } catch {
      // not up yet
    }
    await Bun.sleep(250);
  }
  throw new Error(`vite never answered:\n${viteLog}`);
}

const ago = (min: number) => new Date(Date.now() - min * 60_000).toISOString();
const video = (id: string, title: string, min: number): ReaperProject => ({
  ...createDemoVideoProject(),
  id,
  title,
  created_at: ago(min),
  demo_mode: false,
  video_path: `/e2e/${id}.mp4`,
  revision: 1,
});
const shot = (id: string, title: string, min: number): ReaperProject => ({
  ...createDemoScreenshotProject(),
  id,
  title,
  created_at: ago(min),
  image_path: `/e2e/${id}.png`,
  revision: 1,
});

const engine = {
  mode: "up" as "up" | "dead",
  seq: 1,
  projects: [
    video("e2e-v1", "Onboarding walkthrough", 5),
    video("e2e-v2", "Release notes demo", 30),
    video("e2e-v3", "Bug repro: drag handle", 90),
    shot("e2e-s1", "Settings panel", 10),
  ],
  deleted: [] as string[],
  saved: [] as ReaperProject[],
};

const json = (route: Route, body: unknown, status = 200) =>
  route.fulfill({ status, contentType: "application/json", body: JSON.stringify(body) });

async function fakeEngine(route: Route) {
  if (engine.mode === "dead") return route.abort("connectionrefused");
  const req = route.request();
  const url = new URL(req.url());
  const p = url.pathname;
  const method = req.method();
  if (p === "/api/capabilities") {
    return json(route, {
      has_grim: true,
      has_slurp: true,
      has_gsr: true,
      has_ffmpeg: true,
      has_wl_copy: true,
      has_nvenc: false,
      has_av1: false,
      monitors: [],
      bridge_connected: true,
    });
  }
  if (p === "/api/status") {
    return json(route, {
      recording: false,
      paused: false,
      replay_active: false,
      elapsed_ms: 0,
      fps: 60,
      preset: "balanced",
    });
  }
  if (p === "/api/studio/sync") {
    return json(route, { seq: engine.seq, open_seq: 0, open_project: null });
  }
  if (p === "/api/projects" && method === "GET") return json(route, engine.projects);
  if (p === "/api/projects" && method === "POST") {
    const body = JSON.parse(req.postData() ?? "{}") as { project?: ReaperProject } & ReaperProject;
    const proj = body.project ?? body;
    const next = { ...proj, revision: (proj.revision ?? 0) + 1 };
    engine.saved.push(next);
    const i = engine.projects.findIndex((x) => x.id === next.id);
    if (i >= 0) engine.projects[i] = next;
    else engine.projects.push(next);
    return json(route, next);
  }
  const del = /^\/api\/projects\/([^/]+)$/.exec(p);
  if (del && method === "DELETE") {
    const id = decodeURIComponent(del[1] ?? "");
    engine.deleted.push(id);
    engine.projects = engine.projects.filter((x) => x.id !== id);
    return json(route, { ok: true });
  }
  return json(route, { error: "Not part of this test." }, 404);
}

const errors: string[] = [];
let failures = 0;
const results: string[] = [];

async function step(name: string, fn: () => Promise<void>) {
  try {
    await fn();
    results.push(`ok   ${name}`);
  } catch (err) {
    failures++;
    results.push(`FAIL ${name}\n     ${(err as Error).message.split("\n").join("\n     ")}`);
  }
}

const menu = (page: Page) => page.locator('[role="menu"]').last();

async function menuRows(page: Page): Promise<string[]> {
  const rows = menu(page).locator('[role="menuitem"], [role="menuitemcheckbox"]');
  return (await rows.allInnerTexts()).map((t) => t.split("\n")[0]?.trim() ?? "");
}

async function closeMenus(page: Page) {
  const open = page.locator('[role="menu"][data-open]:not([data-ending-style])');
  for (let i = 0; i < 3 && (await open.count()) > 0; i++) {
    await page.keyboard.press("Escape");
    await page.waitForTimeout(80);
  }
  await page.waitForFunction(() => !document.querySelector('[role="menu"]'), null, {
    timeout: 3000,
  });
}

const activeIn = (page: Page, selector: string) =>
  page.evaluate((sel) => document.activeElement?.closest(sel) !== null, selector);

const card = (page: Page, id: string): Locator =>
  page.locator(`[data-key-scope="library"] [data-project-id="${id}"]`);

async function shoot(page: Page, name: string) {
  await page.waitForTimeout(250);
  const file = path.join(shots, `${name}.png`);
  try {
    await page.screenshot({ path: file });
  } catch {
    await page.waitForTimeout(500);
    await page.screenshot({ path: file });
  }
}

await waitForServer();
const browser = await chromium.launch({ executablePath: chrome, headless: true });
try {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  await ctx.addInitScript(() => {
    if (sessionStorage.getItem("e2e-tour") === "on") return;
    for (const t of ["library", "editor"]) localStorage.setItem(`reaper:tour:${t}`, "done");
  });
  const page = await ctx.newPage();
  page.on("pageerror", (e) => errors.push(`pageerror: ${e.message}`));
  page.on("console", (m) => {
    if (m.type() === "error" && !/Failed to load resource|404/.test(m.text())) {
      errors.push(`console: ${m.text()}`);
    }
  });
  await page.route("**/api/**", fakeEngine);
  await page.goto(`${origin}/`);
  await card(page, "e2e-v1").waitFor({ timeout: 30_000 });
  await page.screenshot().catch(() => null);

  await step("a recording's menu lists its actions, keys shown, delete last", async () => {
    await card(page, "e2e-v1").click({ button: "right" });
    await menu(page).waitFor();
    const rows = await menuRows(page);
    assert.deepEqual(rows, [
      "Open in editor",
      "Export",
      "Copy file",
      "Reveal in Files",
      "Rename…",
      "Duplicate",
      "Delete",
    ]);
    const del = menu(page).locator('[role="menuitem"]').last();
    assert.equal(await del.getAttribute("data-variant"), "destructive");
    assert.match(await menu(page).innerText(), /F2/);
    await shoot(page, "01-library-menu");
  });

  await step("type-ahead moves to the row that starts with the letter", async () => {
    await page.keyboard.press("d");
    const hi = menu(page).locator("[data-highlighted]");
    assert.match((await hi.innerText()).trim(), /^Duplicate/);
  });

  await step("Esc closes the menu and focus goes back to the card", async () => {
    await page.keyboard.press("Escape");
    await page.locator('[role="menu"]').waitFor({ state: "detached" });
    assert.ok(
      await activeIn(page, '[data-key-scope="library"] [data-project-id="e2e-v1"]'),
      "focus left the card",
    );
  });

  await step("Shift+F10 opens the same menu from the keyboard", async () => {
    await card(page, "e2e-v2").locator("button").first().focus();
    await page.keyboard.press("Shift+F10");
    await menu(page).waitFor();
    assert.equal((await menuRows(page))[0], "Open in editor");
    await closeMenus(page);
    assert.ok(await activeIn(page, '[data-key-scope="library"] [data-project-id="e2e-v2"]'));
  });

  await step(
    "rename from the menu saves, and typing Delete in the field deletes nothing",
    async () => {
      await card(page, "e2e-v3").click({ button: "right" });
      await menu(page).getByText("Rename…").click();
      const dialog = page.getByTestId("rename-dialog");
      await dialog.waitFor();
      const input = dialog.locator("input");
      await input.press("End");
      await input.press("Delete");
      await input.press("Backspace");
      await input.fill("Drag handle repro");
      await shoot(page, "02-rename-dialog");
      await input.press("Enter");
      await dialog.waitFor({ state: "detached" });
      await card(page, "e2e-v3").getByText("Drag handle repro").waitFor({ timeout: 5000 });
      assert.equal(await card(page, "e2e-v3").count(), 1, "the card went away");
      assert.ok(
        await activeIn(page, '[data-key-scope="library"] [data-project-id="e2e-v3"]'),
        `focus didn't return: ${await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 120))}`,
      );
      const until = Date.now() + 5000;
      while (!engine.saved.some((p) => p.id === "e2e-v3" && p.title === "Drag handle repro")) {
        assert.ok(Date.now() < until, "the new title never reached the engine");
        await page.waitForTimeout(100);
      }
    },
  );

  await step("Ctrl and Shift click select; the menu then acts on the selection", async () => {
    await card(page, "e2e-v1")
      .locator("button")
      .first()
      .click({ modifiers: ["Control"] });
    await card(page, "e2e-v3")
      .locator("button")
      .first()
      .click({ modifiers: ["Shift"] });
    for (const id of ["e2e-v1", "e2e-v2", "e2e-v3"]) {
      assert.equal(await card(page, id).getAttribute("data-selected"), "true", id);
    }
    await card(page, "e2e-v2").click({ button: "right" });
    await menu(page).waitFor();
    assert.deepEqual(await menuRows(page), [
      "Export 3 recordings",
      "Clear selection",
      "Delete 3 recordings",
    ]);
    await shoot(page, "03-selection-menu");
    await closeMenus(page);
  });

  await step(
    "Delete removes the selection with one Undo, which brings all of it back",
    async () => {
      await card(page, "e2e-v2").locator("button").first().focus();
      await page.keyboard.press("Delete");
      await card(page, "e2e-v1").waitFor({ state: "detached" });
      assert.equal(await card(page, "e2e-v3").count(), 0);
      await shoot(page, "04-deleted-undo");
      await page.getByRole("button", { name: "Undo" }).click();
      await card(page, "e2e-v1").waitFor();
      assert.equal(await card(page, "e2e-v3").count(), 1);
      assert.deepEqual(engine.deleted, []);
    },
  );

  await step("Esc clears the selection", async () => {
    await card(page, "e2e-v1")
      .locator("button")
      .first()
      .click({ modifiers: ["Control"] });
    assert.equal(await card(page, "e2e-v1").getAttribute("data-selected"), "true");
    await page.keyboard.press("Escape");
    assert.equal(await card(page, "e2e-v1").getAttribute("data-selected"), null);
  });

  await step(
    "a dead engine shows the banner, counts down, and goes away when it's back",
    async () => {
      engine.mode = "dead";
      const banner = page.getByTestId("connection-banner");
      await banner.waitFor({ timeout: 10_000 });
      assert.match(await banner.innerText(), /in [12] s|Reconnecting/);
      await page.getByText("Reconnecting…", { exact: true }).waitFor({ timeout: 3000 });
      await shoot(page, "05-connection-banner");
      engine.mode = "up";
      engine.seq++;
      await banner.getByRole("button", { name: "Retry now" }).click();
      await banner.waitFor({ state: "detached", timeout: 5000 });
    },
  );

  await page.goto(`${origin}/?project=${DEMO_VIDEO_ID}`);
  const timeline = page.locator('[aria-label="Timeline"]');
  await timeline.waitFor({ timeout: 30_000 });
  const zooms = page.locator('[data-menu-kind="zoom"]');

  await step("a zoom's menu has settings, a depth submenu, and delete last", async () => {
    await zooms.first().click({ button: "right" });
    await menu(page).waitFor();
    const rows = await menuRows(page);
    assert.equal(rows.at(-1), "Delete");
    assert.ok(rows.includes("Zoom settings") && rows.includes("Duplicate"), rows.join(", "));
    await menu(page).getByText("Depth").hover();
    await page.locator('[role="menu"]').nth(1).waitFor();
    const depths = await page.locator('[role="menuitemradio"]').allInnerTexts();
    assert.ok(
      depths.some((t) => t.includes("2×")),
      depths.join(", "),
    );
    await shoot(page, "06-zoom-menu-depth");
    await closeMenus(page);
  });

  await step("Delete in the inspector never deletes the selected zoom", async () => {
    const before = await zooms.count();
    assert.ok(before > 0, "the demo has no zooms");
    const pressed = () => zooms.first().getAttribute("aria-pressed");
    if ((await pressed()) !== "true") await zooms.first().click();
    await page.waitForTimeout(150);
    assert.equal(await pressed(), "true", "a click didn't select the zoom");
    const control = page.locator('[data-key-scope="inspector"] button').first();
    await control.focus();
    assert.equal(await pressed(), "true", "focusing the inspector deselected the zoom");
    await page.keyboard.press("Delete");
    await page.waitForTimeout(150);
    assert.equal(await zooms.count(), before, "Delete from the inspector removed a zoom");
    await zooms.first().focus();
    assert.equal(
      await zooms.first().getAttribute("aria-pressed"),
      "true",
      "the zoom isn't selected",
    );
    await page.keyboard.press("Delete");
    await page.waitForFunction(
      (n) => document.querySelectorAll('[data-menu-kind="zoom"]').length === n - 1,
      before,
    );
  });

  await step("Esc steps out one region at a time", async () => {
    const control = page.locator('[data-key-scope="inspector"] button').first();
    await control.focus();
    await page.keyboard.press("Escape");
    const region = await page.evaluate(
      () => (document.activeElement as HTMLElement | null)?.dataset.keyScope ?? null,
    );
    assert.equal(region, "inspector");
  });

  await step("a track's menu acts where it was clicked", async () => {
    const track = page.locator('[data-menu-track="video"]').first();
    const box = await track.boundingBox();
    assert.ok(box);
    await page.mouse.click(box.x + box.width * 0.4, box.y + box.height / 2, { button: "right" });
    await menu(page).waitFor();
    const rows = await menuRows(page);
    assert.ok(
      rows.some((r) => r.startsWith("Cut")),
      rows.join(", "),
    );
    assert.match(await menu(page).innerText(), /At \d/);
    await shoot(page, "07-track-menu");
    await closeMenus(page);
  });

  await step("the preview offers to copy or save the frame", async () => {
    await page.locator(".ve-stage").click({ button: "right" });
    await menu(page).waitFor();
    const rows = await menuRows(page);
    assert.ok(rows.includes("Copy frame") && rows.includes("Save frame as PNG"), rows.join(", "));
    await shoot(page, "08-stage-menu");
    await closeMenus(page);
  });

  await step(
    "a menu opened over the first-run tour gets Esc first; the tour gets the next",
    async () => {
      await page.evaluate(() => {
        sessionStorage.setItem("e2e-tour", "on");
        localStorage.removeItem("reaper:tour:library");
      });
      await page.goto(`${origin}/`);
      const tour = page.locator(".tour");
      await tour.waitFor({ timeout: 10_000 });
      await card(page, "e2e-v1").click({ button: "right" });
      await menu(page).waitFor();
      await page.keyboard.press("Escape");
      await page.locator('[role="menu"]').waitFor({ state: "detached" });
      assert.equal(await tour.count(), 1, "Esc closed the tour instead of the menu");
      await page.keyboard.press("Escape");
      await tour.waitFor({ state: "detached" });
    },
  );

  await step("the page logged no errors", async () => {
    assert.deepEqual(errors, []);
  });
} finally {
  await browser.close();
  vite.kill("SIGTERM");
}

console.log(results.join("\n"));
console.log(`screenshots: ${shots}`);
if (failures > 0) {
  console.error(`${failures} failed`);
  process.exit(1);
}
