#!/usr/bin/env bun
/**
 * Screenshot preview == export, in headless Chrome. Mounts the studio's real stage
 * (`tests/browser/shot-lab.tsx`) on each golden in `tests/fixtures/shot-parity.json`, takes a
 * screenshot of the page, exports the PNG through the save path, and compares the pixels:
 *
 * - at 1:1 (device pixel ratio 2, the stage at half the picture's size) the two must match
 *   to within compositor rounding;
 * - at a smaller preview (ratio 1) the export, scaled down, must match within resampling;
 * - where each mark is painted, the pointer must land on that mark (crop, pan, radius clip).
 *
 *   bun run scripts/shot-parity.ts
 *
 * REAPER_E2E_CHROME picks the browser; without one the check is skipped, as shellcheck is.
 * Failing pictures are written under $TMPDIR.
 */
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { chromium, type Browser } from "playwright-core";

const ROOT = path.resolve(import.meta.dir, "..");
const chrome = process.env.REAPER_E2E_CHROME ?? "/usr/bin/google-chrome-stable";
const out = process.env.TMPDIR ?? os.tmpdir();

interface Fixture {
  width: number;
  height: number;
  frame: { padding: number };
  annotations: unknown[];
}

const LIMITS = {
  exact: { mean: 0.5, overFraction: 0.0005 },
  scaled: { mean: 2.5, overFraction: 0.02 },
};

if (!fs.existsSync(chrome)) {
  console.log(`shot parity: ${chrome} not found; skipping`);
  process.exit(0);
}

const { fixtures } = JSON.parse(
  fs.readFileSync(path.join(ROOT, "tests/fixtures/shot-parity.json"), "utf8"),
) as { fixtures: Record<string, Fixture> };

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
    srv.on("error", reject);
  });
}

const port = await freePort();
const vite = spawn(
  "bunx",
  ["vite", "--port", String(port), "--strictPort", "--host", "127.0.0.1", "--logLevel", "error"],
  { cwd: ROOT, stdio: ["ignore", "inherit", "inherit"] },
);
const base = `http://127.0.0.1:${port}`;
const deadline = Date.now() + 60_000;
for (;;) {
  const up = await fetch(`${base}/tests/browser/shot-lab.html`).then(
    (r) => r.ok,
    () => false,
  );
  if (up) break;
  if (Date.now() > deadline) throw new Error("vite never came up");
  await Bun.sleep(200);
}

let browser: Browser | null = null;
let failed = false;
try {
  browser = await chromium.launch({ executablePath: chrome });
  for (const [name, fixture] of Object.entries(fixtures)) {
    const outW = fixture.width + fixture.frame.padding * 2;
    const outH = fixture.height + fixture.frame.padding * 2;
    for (const mode of ["exact", "scaled"] as const) {
      const dpr = mode === "exact" ? 2 : 1;
      const box = { w: outW / 2, h: outH / 2 };
      const context = await browser.newContext({
        viewport: { width: Math.max(1280, box.w + 96), height: Math.max(800, box.h + 96) },
        deviceScaleFactor: dpr,
        reducedMotion: "reduce",
      });
      const page = await context.newPage();
      page.on("pageerror", (e) => console.error(`${name}: ${e.message}`));
      await page.goto(`${base}/tests/browser/shot-lab.html`);
      await page.waitForFunction(() => "labReady" in window, null, { timeout: 60_000 });
      const mounted = await page.evaluate(
        ([p, stage]) =>
          (window as unknown as { lab: { mount: (...a: unknown[]) => Promise<unknown> } }).lab.mount(
            p,
            stage,
          ),
        [fixture, { w: box.w + 48, h: box.h + 48 }] as const,
      );
      const m = mounted as {
        rect: { x: number; y: number; w: number; h: number };
        canvas: { w: number; h: number };
      };
      if (mode === "exact" && (m.canvas.w !== outW || m.canvas.h !== outH)) {
        throw new Error(`${name}: preview is ${m.canvas.w}×${m.canvas.h}, not ${outW}×${outH}`);
      }
      await page.evaluate(() =>
        (window as unknown as { lab: { exportPng: () => Promise<unknown> } }).lab.exportPng(),
      );
      const shot = await page.screenshot({
        clip: { x: m.rect.x, y: m.rect.y, width: m.rect.w, height: m.rect.h },
        type: "png",
        animations: "disabled",
      });
      const diff = (await page.evaluate(
        (b64) =>
          (window as unknown as { lab: { compare: (s: string) => Promise<unknown> } }).lab.compare(
            b64,
          ),
        shot.toString("base64"),
      )) as { w: number; h: number; mean: number; max: number; overFraction: number };
      const hits = (await page.evaluate(() =>
        (window as unknown as { lab: { hitCheck: () => unknown } }).lab.hitCheck(),
      )) as { checked: number; misses: string[] };
      const limit = LIMITS[mode];
      const ok =
        diff.mean <= limit.mean && diff.overFraction <= limit.overFraction && !hits.misses.length;
      console.log(
        `${ok ? "ok  " : "FAIL"} ${name.padEnd(12)} ${mode.padEnd(6)} ${diff.w}×${diff.h}  mean ${diff.mean.toFixed(3)}  >24: ${(diff.overFraction * 100).toFixed(3)} %  max ${diff.max}  hits ${hits.checked - hits.misses.length}/${hits.checked}${hits.misses.length ? `  missed: ${hits.misses.join(", ")}` : ""}`,
      );
      if (!ok) {
        failed = true;
        const file = path.join(out, `shot-parity-${name}-${mode}-preview.png`);
        fs.writeFileSync(file, shot);
        console.log(`     preview written to ${file}`);
      }
      await context.close();
    }
  }
} finally {
  await browser?.close();
  vite.kill();
}

if (failed) {
  console.error("shot parity: the preview and the saved PNG differ");
  process.exit(1);
}
console.log("shot parity: preview and export agree");
