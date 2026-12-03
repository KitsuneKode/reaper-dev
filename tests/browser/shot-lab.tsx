import "@fontsource-variable/geist/index.css";
import "../../src/styles/app.css";
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { createRoot, type Root } from "react-dom/client";
import { shotGeometry, shotUnit, sourceToFrame } from "../../src/editor/annotations";
import { ShotCanvas } from "../../src/editor/screenshot/ShotCanvas";
import { useShotDrawing } from "../../src/editor/screenshot/useShotDrawing";
import { useShotHistory } from "../../src/editor/screenshot/useShotHistory";
import { useRedactionCells, useShotImage } from "../../src/editor/screenshot/useShotImage";
import { encodeShotPng, prepareShot, type ShotSource } from "../../src/editor/shotRender";
import type { AnnotationItem, ScreenshotProject } from "../../src/lib/types";

/**
 * A page that mounts the studio's real screenshot stage in headless Chrome, for
 * `scripts/shot-parity.ts` (preview == export, in the gate) and `scripts/shot-bench.ts`.
 */
interface Controller {
  project: ScreenshotProject | null;
  source: ShotSource | null;
  set: ((p: ScreenshotProject) => void) | null;
}

const controller: Controller = { project: null, source: null, set: null };

function Stage({
  initial,
  src,
  stage,
}: {
  initial: ScreenshotProject;
  src: string;
  stage: { w: number; h: number };
}) {
  const [project, setProject] = useState(initial);
  const projectRef = useRef(project);
  const g = shotGeometry(project);
  const u = shotUnit(g.W, g.H);
  const source = useShotImage(src);
  const cells = useRedactionCells(source, g.W, g.H);
  const history = useShotHistory(projectRef, setProject);
  const drawing = useShotDrawing({
    tool: "select",
    color: "#F5A524",
    strokeWidth: 4,
    redactStyle: "pixelate",
    W: g.W,
    H: g.H,
    u,
    projectRef,
    history,
    setSelectedId: () => {},
  });
  useEffect(() => {
    projectRef.current = project;
    controller.project = project;
  }, [project]);
  useEffect(() => {
    controller.source = source;
  }, [source]);
  useEffect(() => {
    controller.set = (p) => {
      projectRef.current = p;
      controller.project = p;
      setProject(p);
    };
  }, []);
  return (
    <div id="stage" style={{ width: stage.w, height: stage.h, display: "flex" }}>
      <ShotCanvas
        project={project}
        source={source}
        cells={cells}
        dims={{ ...g, u }}
        tool="select"
        color="#F5A524"
        selected={null}
        drawing={drawing}
      />
    </div>
  );
}

function fixtureImage(w: number, h: number): Promise<Blob> {
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d");
  if (!ctx) throw new Error("no 2d context");
  ctx.fillStyle = "#1e1f24";
  ctx.fillRect(0, 0, w, h);
  let seed = 7;
  const rnd = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  const row = Math.max(12, Math.round(h / 40));
  ctx.font = `${Math.round(row * 0.6)}px sans-serif`;
  for (let y = 0; y < h; y += row) {
    for (let x = 0; x < w; x += Math.round(w / 6)) {
      ctx.fillStyle = `hsl(${Math.round(rnd() * 360)},40%,${30 + Math.round(rnd() * 40)}%)`;
      if (rnd() > 0.6) ctx.fillRect(x + 8, y + 4, w / 8, row * 0.5);
      else {
        ctx.fillStyle = "#d8dae0";
        ctx.fillText(`const value = compute(${Math.round(rnd() * 1e6)});`, x + 8, y + row * 0.7);
      }
    }
  }
  return new Promise((resolve, reject) =>
    c.toBlob((b) => (b ? resolve(b) : reject(new Error("encode failed"))), "image/png"),
  );
}

let root: Root | null = null;
const raf = () => new Promise<number>((r) => requestAnimationFrame(r));
const previewCanvas = () => document.querySelector<HTMLCanvasElement>("#stage canvas");
const quantile = (xs: number[], p: number) => {
  const s = xs.toSorted((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(p * s.length))] ?? 0;
};
const stats = (xs: number[]) => ({
  n: xs.length,
  p50: Math.round(quantile(xs, 0.5) * 100) / 100,
  p95: Math.round(quantile(xs, 0.95) * 100) / 100,
});

async function mount(project: ScreenshotProject, stage: { w: number; h: number }) {
  root?.unmount();
  controller.source = null;
  const blob = await fixtureImage(project.width, project.height);
  const url = URL.createObjectURL(blob);
  const el = document.getElementById("root");
  if (!el) throw new Error("no root");
  root = createRoot(el);
  performance.clearMarks("reaper:shot-paint");
  const t0 = performance.now();
  root.render(<Stage initial={project} src={url} stage={stage} />);
  for (;;) {
    await raf();
    const c = previewCanvas();
    if (c?.dataset.painted !== undefined) break;
    if (performance.now() - t0 > 8000) throw new Error("the preview never painted");
  }
  const first = performance.getEntriesByName("reaper:shot-paint")[0];
  await raf();
  const c = previewCanvas();
  const r = c?.getBoundingClientRect();
  return {
    openMs: (first?.startTime ?? performance.now()) - t0,
    bytes: blob.size,
    rect: r ? { x: r.x, y: r.y, w: r.width, h: r.height } : null,
    canvas: c ? { w: c.width, h: c.height } : null,
  };
}

let lastExport: Blob | null = null;

async function exportPng() {
  const p = controller.project;
  if (!p) throw new Error("nothing mounted");
  const t0 = performance.now();
  lastExport = await encodeShotPng(await prepareShot(p, controller.source));
  return { ms: performance.now() - t0, bytes: lastExport.size };
}

async function pixelsOf(blob: Blob, w: number, h: number) {
  const bmp = await createImageBitmap(blob);
  const c = new OffscreenCanvas(w, h);
  const ctx = c.getContext("2d");
  if (!ctx) throw new Error("no 2d context");
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(bmp, 0, 0, w, h);
  bmp.close();
  return ctx.getImageData(0, 0, w, h).data;
}

/** Compares a screenshot of the stage with the exported PNG, scaled to the same size. */
async function compare(screenshotB64: string, threshold = 24) {
  if (!lastExport) throw new Error("export first");
  const shot = await (await fetch(`data:image/png;base64,${screenshotB64}`)).blob();
  const bmp = await createImageBitmap(shot);
  const { width: w, height: h } = bmp;
  bmp.close();
  const [a, b] = await Promise.all([pixelsOf(shot, w, h), pixelsOf(lastExport, w, h)]);
  let sum = 0;
  let max = 0;
  let over = 0;
  for (let i = 0; i < a.length; i += 4) {
    const d = Math.max(
      Math.abs((a[i] ?? 0) - (b[i] ?? 0)),
      Math.abs((a[i + 1] ?? 0) - (b[i + 1] ?? 0)),
      Math.abs((a[i + 2] ?? 0) - (b[i + 2] ?? 0)),
    );
    sum += d;
    if (d > max) max = d;
    if (d > threshold) over += 1;
  }
  const n = a.length / 4;
  return { w, h, mean: sum / n, max, overFraction: over / n };
}

function inkPoint(a: AnnotationItem, p: ScreenshotProject): { x: number; y: number } {
  const mid = (u: number, v: number) => (u + v) / 2;
  switch (a.kind) {
    case "blur":
      return sourceToFrame(p, p.width, p.height, mid(a.x1, a.x2), mid(a.y1, a.y2));
    case "rect":
    case "ellipse":
      return { x: Math.min(a.x1, a.x2), y: mid(a.y1, a.y2) };
    case "spotlight":
      return { x: mid(a.x1, a.x2), y: Math.min(a.y1, a.y2) };
    case "arrow":
      return { x: a.x1 * 0.4 + a.x2 * 0.6, y: a.y1 * 0.4 + a.y2 * 0.6 };
    case "pen": {
      const pts = a.points ?? [];
      return pts[Math.floor(pts.length / 2)] ?? { x: a.x1, y: a.y1 };
    }
    case "text":
      return { x: a.x1 + 0.004, y: a.y1 };
    default:
      return { x: mid(a.x1, a.x2), y: mid(a.y1, a.y2) };
  }
}

/** Where each mark is painted, the pointer must find that mark. */
function hitCheck() {
  const p = controller.project;
  const svg = document.querySelector<SVGSVGElement>("#stage svg");
  if (!p || !svg) throw new Error("nothing mounted");
  const r = svg.getBoundingClientRect();
  const misses: string[] = [];
  let checked = 0;
  for (const a of p.annotations) {
    const pt = inkPoint(a, p);
    if (pt.x <= 0.01 || pt.y <= 0.01 || pt.x >= 0.99 || pt.y >= 0.99) continue;
    checked += 1;
    const el = document.elementFromPoint(r.left + pt.x * r.width, r.top + pt.y * r.height);
    const got = el?.closest("[data-mark]")?.getAttribute("data-mark") ?? null;
    if (got !== a.id) misses.push(`${a.id} → ${got ?? "nothing"}`);
  }
  return { checked, misses };
}

const jsTimes: number[] = [];

function step(next: ScreenshotProject) {
  const set = controller.set;
  if (!set) throw new Error("nothing mounted");
  const t = performance.now();
  flushSync(() => set(next));
  jsTimes.push(performance.now() - t);
  previewCanvas()?.getContext("2d")?.getImageData(0, 0, 1, 1);
  return performance.now() - t;
}

function takeJs() {
  const s = stats(jsTimes);
  jsTimes.length = 0;
  return s;
}

async function slider(kind: "padding" | "radius" | "shadow" | "backdrop", frames = 90) {
  const times: number[] = [];
  for (let i = 0; i < frames; i++) {
    await raf();
    const p = controller.project;
    if (!p) break;
    const k = i % 30;
    const next =
      kind === "padding"
        ? { ...p, frame: { ...p.frame, padding: 40 + k * 4 } }
        : kind === "radius"
          ? { ...p, frame: { ...p.frame, radius: k * 2 } }
          : kind === "shadow"
            ? { ...p, frame: { ...p.frame, shadow: k / 30 } }
            : { ...p, backdrop: { ...p.backdrop, angle: k * 12 } };
    times.push(step(next));
  }
  return stats(times);
}

async function dragMark(frames = 90) {
  const times: number[] = [];
  for (let i = 0; i < frames; i++) {
    await raf();
    const p = controller.project;
    if (!p) break;
    const d = (i % 30) / 300;
    const annotations = p.annotations.map((a, j) =>
      j === 0 ? { ...a, x1: 0.2 + d, x2: 0.5 + d } : a,
    );
    times.push(step({ ...p, annotations }));
  }
  return stats(times);
}

async function drawPen(frames = 90) {
  const times: number[] = [];
  const base = controller.project;
  if (!base) throw new Error("nothing mounted");
  for (let i = 0; i < frames; i++) {
    await raf();
    const points = Array.from({ length: i + 2 }, (_, k) => ({
      x: 0.1 + k * 0.006,
      y: 0.5 + Math.sin(k / 5) * 0.1,
    }));
    const pen: AnnotationItem = {
      id: "pen-draft",
      kind: "pen",
      x1: 0.1,
      y1: 0.4,
      x2: 0.7,
      y2: 0.6,
      color: "#FF453A",
      stroke_width: 4,
      points,
    };
    const p = controller.project ?? base;
    times.push(step({ ...p, annotations: [...base.annotations, pen] }));
  }
  return stats(times);
}

function addRedaction(style: "pixelate" | "blur") {
  const p = controller.project;
  if (!p) throw new Error("nothing mounted");
  const a: AnnotationItem = {
    id: `r-${style}-${p.annotations.length}`,
    kind: "blur",
    x1: 0.1,
    y1: 0.1,
    x2: 0.4,
    y2: 0.3,
    color: "#000000",
    stroke_width: 4,
    redact_style: style,
    text: style,
  };
  return step({ ...p, annotations: [...p.annotations, a] });
}

function noop(frames = 30) {
  const times: number[] = [];
  for (let i = 0; i < frames; i++) {
    const t = performance.now();
    previewCanvas()?.getContext("2d")?.getImageData(0, 0, 1, 1);
    times.push(performance.now() - t);
  }
  return stats(times);
}

Object.assign(window, {
  lab: {
    mount,
    exportPng,
    compare,
    hitCheck,
    slider,
    dragMark,
    drawPen,
    addRedaction,
    noop,
    takeJs,
  },
  labReady: true,
});
