import { drawDemoReleasePage } from "../lib/artwork";
import type { AnnotationItem, AnnotationPoint, RedactStyle, ScreenshotProject } from "../lib/types";
import { MARK_SPEC as S } from "./markSpec";

export type { RedactStyle };

type Ctx2D = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

export const REDACT_STYLES: readonly RedactStyle[] = ["pixelate", "blur", "solid"];
export const REDACT_SOLID_FILL = S.redact.solid;
export const FONT_STACK = S.fontFamily;

export function isRedactStyle(v: unknown): v is RedactStyle {
  return REDACT_STYLES.some((s) => s === v);
}

export function redactStyleOf(a: Pick<AnnotationItem, "redact_style" | "text">): RedactStyle {
  if (isRedactStyle(a.redact_style)) return a.redact_style;
  return isRedactStyle(a.text) ? a.text : "pixelate";
}

export function needsRedactionCells(annotations: readonly AnnotationItem[]): boolean {
  return annotations.some((a) => a.kind === "blur" && redactStyleOf(a) !== "solid");
}

/** Changes whenever what a redaction hides changes: its box, its style, or the crop. */
export function privacySignature(p: Pick<ScreenshotProject, "annotations" | "crop">): string {
  let key = `${p.crop?.zoom ?? 1},${p.crop?.x ?? 0},${p.crop?.y ?? 0}|`;
  for (const a of p.annotations) {
    if (a.kind !== "blur") continue;
    key += `${a.x1},${a.y1},${a.x2},${a.y2},${redactStyleOf(a)};`;
  }
  return key;
}

export function shotUnit(w: number, h: number): number {
  return Math.max(w, h) / S.unitBasis;
}

export function shotGeometry(p: Pick<ScreenshotProject, "width" | "height" | "frame">) {
  const W = Math.max(1, Math.round(p.width));
  const H = Math.max(1, Math.round(p.height));
  const pad = Math.max(0, Math.min(320, Math.round(p.frame.padding)));
  return { W, H, pad, outW: W + pad * 2, outH: H + pad * 2 };
}

export type ShotGeometry = ReturnType<typeof shotGeometry>;

export function frameRadius(p: Pick<ScreenshotProject, "frame">, W: number, H: number): number {
  return Math.max(0, Math.min(p.frame.radius, W / 2, H / 2));
}

export function strokeOf(a: AnnotationItem, u: number): number {
  return a.stroke_width * S.strokePerWidth * u;
}

export function arrowGeometry(a: AnnotationItem, W: number, H: number, u: number) {
  const x1 = a.x1 * W;
  const y1 = a.y1 * H;
  const x2 = a.x2 * W;
  const y2 = a.y2 * H;
  const sw = strokeOf(a, u);
  const len = Math.hypot(x2 - x1, y2 - y1);
  const k = S.arrow;
  const ux = len > 0 ? (x2 - x1) / len : 1;
  const uy = len > 0 ? (y2 - y1) / len : 0;
  const nx = -uy;
  const ny = ux;
  const head = Math.min(sw * k.head, len * k.headMaxOfLength);
  const wing = Math.max(Math.min(sw * k.wing, len * k.wingMaxOfLength), sw * k.wingMin);
  const sweep = head * k.sweep;
  const bx = x2 - ux * head;
  const by = y2 - uy * head;
  const at = (px: number, py: number, along: number, side: number): [number, number] => [
    px + ux * along + nx * side,
    py + uy * along + ny * side,
  ];
  const outline: [number, number][] = [
    at(x1, y1, 0, sw * k.tail),
    at(bx, by, sweep, sw * k.neck),
    at(bx, by, -sweep, wing),
    [x2, y2],
    at(bx, by, -sweep, -wing),
    at(bx, by, sweep, -sw * k.neck),
    at(x1, y1, 0, -sw * k.tail),
  ];
  return { x1, y1, x2, y2, sw, len, outline };
}

export function rectOf(a: AnnotationItem, W: number, H: number) {
  const x = Math.min(a.x1, a.x2) * W;
  const y = Math.min(a.y1, a.y2) * H;
  return { x, y, w: Math.abs(a.x2 - a.x1) * W, h: Math.abs(a.y2 - a.y1) * H };
}

export function ellipseOf(a: AnnotationItem, W: number, H: number) {
  const r = rectOf(a, W, H);
  return { cx: r.x + r.w / 2, cy: r.y + r.h / 2, rx: r.w / 2, ry: r.h / 2 };
}

export type PenSink = Pick<CanvasPath, "moveTo" | "lineTo" | "quadraticCurveTo">;

export function tracePen(
  sink: PenSink,
  points: readonly AnnotationPoint[],
  W: number,
  H: number,
): void {
  const first = points[0];
  if (!first) return;
  sink.moveTo(first.x * W, first.y * H);
  points.slice(1, -1).forEach((p, i) => {
    const next = points[i + 2] ?? p;
    sink.quadraticCurveTo(p.x * W, p.y * H, ((p.x + next.x) / 2) * W, ((p.y + next.y) / 2) * H);
  });
  const last = points[points.length - 1] ?? first;
  sink.lineTo(last.x * W, last.y * H);
}

const svgNum = (v: number) => String(Math.round(v * 100) / 100);

export function penPathData(points: readonly AnnotationPoint[], W: number, H: number): string {
  const parts: string[] = [];
  tracePen(
    {
      moveTo: (x, y) => parts.push(`M${svgNum(x)} ${svgNum(y)}`),
      lineTo: (x, y) => parts.push(`L${svgNum(x)} ${svgNum(y)}`),
      quadraticCurveTo: (cx, cy, x, y) =>
        parts.push(`Q${svgNum(cx)} ${svgNum(cy)} ${svgNum(x)} ${svgNum(y)}`),
    },
    points,
    W,
    H,
  );
  return parts.join(" ");
}

export function pointsBounds(points: readonly AnnotationPoint[]) {
  const first = points[0];
  if (!first) return null;
  let x1 = first.x;
  let y1 = first.y;
  let x2 = first.x;
  let y2 = first.y;
  for (const p of points) {
    x1 = Math.min(x1, p.x);
    y1 = Math.min(y1, p.y);
    x2 = Math.max(x2, p.x);
    y2 = Math.max(y2, p.y);
  }
  return { x1, y1, x2, y2 };
}

export function stepRadius(u: number) {
  return S.step.radius * u;
}

export function textFont(u: number) {
  return `${S.text.fontWeight} ${Math.round(S.text.fontSize * u)}px ${FONT_STACK}`;
}

export function stepFont(u: number) {
  return `${S.step.fontWeight} ${Math.round(S.step.fontSize * u)}px ${FONT_STACK}`;
}

let measureCtx: Ctx2D | null = null;

function measurer(): Ctx2D | null {
  if (measureCtx) return measureCtx;
  if (typeof OffscreenCanvas !== "undefined") measureCtx = new OffscreenCanvas(1, 1).getContext("2d");
  else if (typeof document !== "undefined")
    measureCtx = document.createElement("canvas").getContext("2d");
  return measureCtx;
}

export function textBox(a: AnnotationItem, W: number, H: number, u: number) {
  const label = a.text ?? "";
  const ctx = measurer();
  let tw = label.length * 11 * u;
  if (ctx) {
    ctx.font = textFont(u);
    tw = ctx.measureText(label).width;
  }
  const padX = S.text.padX * u;
  const h = S.text.height * u;
  return { x: a.x1 * W, y: a.y1 * H - h / 2, w: tw + padX * 2, h, padX, r: S.text.radius * u };
}

export function inkOn(color: string): string {
  const hex = color.replace("#", "");
  if (hex.length !== 6) return S.ink.light;
  const r = parseInt(hex.slice(0, 2), 16) / 255;
  const g = parseInt(hex.slice(2, 4), 16) / 255;
  const b = parseInt(hex.slice(4, 6), 16) / 255;
  const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
  return lum > S.ink.lumaThreshold ? S.ink.dark : S.ink.light;
}

/** Small images a redaction is painted from: one cell per mosaic block, and a soft blur. */
export interface RedactionCells {
  pixelate: CanvasImageSource;
  blur: CanvasImageSource;
}

export function redactionCellSizes(W: number, H: number) {
  const u = shotUnit(W, H);
  const r = S.redact;
  const cells = (f: number): [number, number] => [
    Math.max(1, Math.round(W / f)),
    Math.max(1, Math.round(H / f)),
  ];
  return {
    pixelate: cells(Math.max(r.pixelateCellMin, r.pixelateCell * u)),
    blurCoarse: cells(Math.max(r.blurCoarseMin, r.blurCoarse * u)),
    blurFine: cells(Math.max(r.blurFineMin, r.blurFine * u)),
  };
}

export function croppedTransform(W: number, H: number, zoom: number, x: number, y: number) {
  const z = Math.max(1, Math.min(2.5, zoom || 1));
  const cx = Math.max(-0.5, Math.min(0.5, x || 0));
  const cy = Math.max(-0.5, Math.min(0.5, y || 0));
  return {
    zoom: z,
    tx: W / 2 + cx * W * (z - 1),
    ty: H / 2 + cy * H * (z - 1),
  };
}

export function cropOf(p: Pick<ScreenshotProject, "crop">, W: number, H: number) {
  const zoom = p.crop?.zoom ?? 1;
  return zoom > 1.001 ? croppedTransform(W, H, zoom, p.crop?.x ?? 0, p.crop?.y ?? 0) : null;
}

/** Redactions live in source-image space; the frame shows that image through the crop. */
export function sourceToFrame(
  p: Pick<ScreenshotProject, "crop">,
  W: number,
  H: number,
  x: number,
  y: number,
) {
  const t = cropOf(p, W, H);
  if (!t) return { x, y };
  return { x: ((x * W - W / 2) * t.zoom + t.tx) / W, y: ((y * H - H / 2) * t.zoom + t.ty) / H };
}

export function frameToSource(
  p: Pick<ScreenshotProject, "crop">,
  W: number,
  H: number,
  x: number,
  y: number,
) {
  const t = cropOf(p, W, H);
  if (!t) return { x, y };
  return { x: ((x * W - t.tx) / t.zoom + W / 2) / W, y: ((y * H - t.ty) / t.zoom + H / 2) / H };
}

/** A redaction's box as it shows in the frame (crop applied), for hit-testing and outlines. */
export function redactionInFrame(
  p: Pick<ScreenshotProject, "crop">,
  a: AnnotationItem,
  W: number,
  H: number,
): AnnotationItem {
  if (!cropOf(p, W, H)) return a;
  const a1 = sourceToFrame(p, W, H, a.x1, a.y1);
  const a2 = sourceToFrame(p, W, H, a.x2, a.y2);
  return { ...a, x1: a1.x, y1: a1.y, x2: a2.x, y2: a2.y };
}

const artCache = new Map<string, HTMLCanvasElement>();

export function demoArtwork(W: number, H: number): HTMLCanvasElement {
  const key = `${W}x${H}`;
  const hit = artCache.get(key);
  if (hit) return hit;
  const c = document.createElement("canvas");
  c.width = W;
  c.height = H;
  const ctx = c.getContext("2d");
  if (ctx) drawDemoReleasePage(ctx, W, H);
  artCache.set(key, c);
  return c;
}

function shadowPass(ctx: Ctx2D, u: number, paint: () => void) {
  ctx.save();
  ctx.translate(0, S.shadow.dy * u);
  ctx.globalAlpha *= S.shadow.alpha;
  ctx.strokeStyle = "#000000";
  ctx.fillStyle = "#000000";
  paint();
  ctx.restore();
}

function strokeWithShadow(ctx: Ctx2D, color: string, width: number, u: number, path: () => void) {
  ctx.lineWidth = width;
  shadowPass(ctx, u, () => {
    path();
    ctx.stroke();
  });
  path();
  ctx.strokeStyle = color;
  ctx.stroke();
}

function sheen(ctx: Ctx2D, y0: number, y1: number, top: number, stop: number) {
  const g = ctx.createLinearGradient(0, y0, 0, y1);
  g.addColorStop(0, `rgba(255, 255, 255, ${top})`);
  g.addColorStop(stop, "rgba(255, 255, 255, 0)");
  return g;
}

function drawArrow(ctx: Ctx2D, a: AnnotationItem, W: number, H: number, u: number) {
  const g = arrowGeometry(a, W, H, u);
  if (g.len < 1) return;
  const path = () => {
    ctx.beginPath();
    g.outline.forEach(([x, y], i) => (i === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y)));
    ctx.closePath();
  };
  shadowPass(ctx, u, () => {
    path();
    ctx.lineWidth = S.arrow.shadowSpread * u;
    ctx.fill();
    ctx.stroke();
  });
  path();
  ctx.fillStyle = a.color;
  ctx.fill();
}

function drawStep(ctx: Ctx2D, a: AnnotationItem, W: number, H: number, u: number) {
  const k = S.step;
  const rad = stepRadius(u);
  const cx = a.x1 * W;
  const cy = a.y1 * H;
  for (const s of k.shadows) {
    ctx.beginPath();
    ctx.arc(cx, cy + k.shadowDy * u, rad + s.spread * u, 0, Math.PI * 2);
    ctx.fillStyle = `rgba(0, 0, 0, ${s.alpha})`;
    ctx.fill();
  }
  ctx.beginPath();
  ctx.arc(cx, cy, rad, 0, Math.PI * 2);
  ctx.fillStyle = a.color;
  ctx.fill();
  ctx.fillStyle = sheen(ctx, cy - rad, cy + rad, k.sheenTop, k.sheenStop);
  ctx.fill();
  ctx.lineWidth = k.ring * u;
  ctx.strokeStyle = k.ringColor;
  ctx.stroke();
  ctx.fillStyle = inkOn(a.color);
  ctx.font = stepFont(u);
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(String(a.step_number ?? 1), cx, cy + k.baselineNudge * u);
}

function drawText(ctx: Ctx2D, a: AnnotationItem, W: number, H: number, u: number) {
  if (!a.text) return;
  const k = S.text;
  const b = textBox(a, W, H, u);
  for (const s of k.shadows) {
    const d = s.spread * u;
    ctx.beginPath();
    ctx.roundRect(b.x - d, b.y - d + s.dy * u, b.w + d * 2, b.h + d * 2, b.r + d);
    ctx.fillStyle = `rgba(0, 0, 0, ${s.alpha})`;
    ctx.fill();
  }
  ctx.beginPath();
  ctx.roundRect(b.x, b.y, b.w, b.h, b.r);
  ctx.fillStyle = a.color;
  ctx.fill();
  ctx.fillStyle = sheen(ctx, b.y, b.y + b.h, k.sheenTop, k.sheenStop);
  ctx.fill();
  ctx.fillStyle = inkOn(a.color);
  ctx.font = textFont(u);
  ctx.textAlign = "left";
  ctx.textBaseline = "middle";
  ctx.fillText(a.text, b.x + b.padX, b.y + b.h / 2 + k.baselineNudge * u);
}

export function drawRedaction(
  ctx: Ctx2D,
  a: AnnotationItem,
  W: number,
  H: number,
  cells: RedactionCells | null,
) {
  const u = shotUnit(W, H);
  const r = rectOf(a, W, H);
  if (r.w <= 0 || r.h <= 0) return;
  ctx.save();
  ctx.beginPath();
  ctx.roundRect(r.x, r.y, r.w, r.h, Math.min(S.redact.radius * u, r.w / 2, r.h / 2));
  ctx.clip();
  const style = redactStyleOf(a);
  const layer = cells && style !== "solid" ? cells[style] : null;
  if (layer) {
    ctx.imageSmoothingEnabled = style === "blur";
    if (style === "blur") ctx.imageSmoothingQuality = "high";
    ctx.drawImage(layer, 0, 0, W, H);
  } else {
    ctx.fillStyle = style === "solid" ? S.redact.solid : S.redact.pending;
    ctx.fillRect(r.x, r.y, r.w, r.h);
  }
  ctx.restore();
}

export function drawAnnotation(
  ctx: Ctx2D,
  a: AnnotationItem,
  W: number,
  H: number,
  cells: RedactionCells | null,
) {
  if (a.kind === "blur") {
    drawRedaction(ctx, a, W, H, cells);
    return;
  }
  const u = shotUnit(W, H);
  ctx.save();
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  if (a.kind === "arrow") {
    drawArrow(ctx, a, W, H, u);
  } else if (a.kind === "rect") {
    const r = rectOf(a, W, H);
    const rad = Math.min(S.rect.radius * u, r.w / 2, r.h / 2);
    strokeWithShadow(ctx, a.color, strokeOf(a, u), u, () => {
      ctx.beginPath();
      ctx.roundRect(r.x, r.y, r.w, r.h, rad);
    });
  } else if (a.kind === "ellipse") {
    const e = ellipseOf(a, W, H);
    strokeWithShadow(ctx, a.color, strokeOf(a, u), u, () => {
      ctx.beginPath();
      ctx.ellipse(e.cx, e.cy, e.rx, e.ry, 0, 0, Math.PI * 2);
    });
  } else if (a.kind === "pen" && a.points?.length) {
    const points = a.points;
    strokeWithShadow(ctx, a.color, strokeOf(a, u), u, () => {
      ctx.beginPath();
      tracePen(ctx, points, W, H);
    });
  } else if (a.kind === "highlight") {
    const r = rectOf(a, W, H);
    ctx.globalAlpha = S.highlight.alpha;
    ctx.fillStyle = a.color;
    ctx.beginPath();
    ctx.roundRect(r.x, r.y, r.w, r.h, Math.min(S.highlight.radius * u, r.w / 2, r.h / 2));
    ctx.fill();
  } else if (a.kind === "spotlight") {
    const r = rectOf(a, W, H);
    const rad = Math.min(S.spotlight.radius * u, r.w / 2, r.h / 2);
    ctx.fillStyle = S.spotlight.dim;
    ctx.beginPath();
    ctx.rect(0, 0, W, H);
    ctx.roundRect(r.x, r.y, r.w, r.h, rad);
    ctx.fill("evenodd");
    ctx.strokeStyle = S.spotlight.line;
    ctx.lineWidth = S.spotlight.lineWidth * u;
    ctx.beginPath();
    ctx.roundRect(r.x, r.y, r.w, r.h, rad);
    ctx.stroke();
  } else if (a.kind === "step") {
    drawStep(ctx, a, W, H, u);
  } else if (a.kind === "text") {
    drawText(ctx, a, W, H, u);
  }
  ctx.restore();
}
