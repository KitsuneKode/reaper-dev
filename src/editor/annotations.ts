import { drawDemoReleasePage } from "../lib/artwork";
import type { AnnotationItem, AnnotationPoint, RedactStyle, ScreenshotProject } from "../lib/types";
import { paintBackdrop } from "./composite";

export type { RedactStyle };

export const REDACT_STYLES: readonly RedactStyle[] = ["pixelate", "blur", "solid"];
export const REDACT_SOLID_FILL = "#000000";

export function isRedactStyle(v: unknown): v is RedactStyle {
  return REDACT_STYLES.some((s) => s === v);
}

export function redactStyleOf(a: Pick<AnnotationItem, "redact_style" | "text">): RedactStyle {
  if (isRedactStyle(a.redact_style)) return a.redact_style;
  return isRedactStyle(a.text) ? a.text : "pixelate";
}

export function needsDerivedLayers(annotations: readonly AnnotationItem[]): boolean {
  return annotations.some((a) => a.kind === "blur" && redactStyleOf(a) !== "solid");
}

export function shotUnit(w: number, h: number): number {
  return Math.max(w, h) / 1440;
}

export function shotGeometry(p: Pick<ScreenshotProject, "width" | "height" | "frame">) {
  const W = Math.max(1, Math.round(p.width));
  const H = Math.max(1, Math.round(p.height));
  const pad = Math.max(0, Math.min(320, Math.round(p.frame.padding)));
  return { W, H, pad, outW: W + pad * 2, outH: H + pad * 2 };
}

export function strokeOf(a: AnnotationItem, u: number): number {
  return a.stroke_width * 1.5 * u;
}

export function arrowGeometry(a: AnnotationItem, W: number, H: number, u: number) {
  const x1 = a.x1 * W;
  const y1 = a.y1 * H;
  const x2 = a.x2 * W;
  const y2 = a.y2 * H;
  const sw = strokeOf(a, u);
  const len = Math.hypot(x2 - x1, y2 - y1) || 1;
  const headLen = Math.min(len * 0.6, Math.max(16 * u, sw * 3.6));
  const headHalf = headLen * 0.52;
  const ux = (x2 - x1) / len;
  const uy = (y2 - y1) / len;
  const bx = x2 - ux * headLen;
  const by = y2 - uy * headLen;
  const shaftEndX = x2 - ux * headLen * 0.6;
  const shaftEndY = y2 - uy * headLen * 0.6;
  const head: [number, number][] = [
    [x2, y2],
    [bx - uy * headHalf, by + ux * headHalf],
    [bx + uy * headHalf, by - ux * headHalf],
  ];
  return { x1, y1, shaftEndX, shaftEndY, head, sw };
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
  return 17 * u;
}

export const FONT_STACK = `"Geist Variable", "Inter", ui-sans-serif, system-ui, sans-serif`;
let measureCtx: CanvasRenderingContext2D | null = null;

export function textFont(u: number) {
  return `600 ${Math.round(20 * u)}px ${FONT_STACK}`;
}

export function textBox(a: AnnotationItem, W: number, H: number, u: number) {
  if (!measureCtx) measureCtx = document.createElement("canvas").getContext("2d");
  const label = a.text ?? "";
  let tw = label.length * 11 * u;
  if (measureCtx) {
    measureCtx.font = textFont(u);
    tw = measureCtx.measureText(label).width;
  }
  const padX = 12 * u;
  const h = 38 * u;
  return { x: a.x1 * W, y: a.y1 * H - h / 2, w: tw + padX * 2, h, padX, r: 9 * u };
}

export function inkOn(color: string): string {
  const hex = color.replace("#", "");
  if (hex.length !== 6) return "#ffffff";
  const r = parseInt(hex.slice(0, 2), 16) / 255;
  const g = parseInt(hex.slice(2, 4), 16) / 255;
  const b = parseInt(hex.slice(4, 6), 16) / 255;
  const lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
  return lum > 0.6 ? "#0A0A0A" : "#FFFFFF";
}

export interface DerivedLayers {
  pixelate: HTMLCanvasElement;
  blur: HTMLCanvasElement;
}

const derivedCache = new WeakMap<object, DerivedLayers>();
const artCache = new Map<string, HTMLCanvasElement>();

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

function resample(
  source: CanvasImageSource,
  W: number,
  H: number,
  factor: number,
  smooth: boolean,
) {
  const sw = Math.max(1, Math.round(W / factor));
  const sh = Math.max(1, Math.round(H / factor));
  const small = document.createElement("canvas");
  small.width = sw;
  small.height = sh;
  const sctx = small.getContext("2d")!;
  sctx.imageSmoothingEnabled = true;
  sctx.imageSmoothingQuality = "high";
  sctx.drawImage(source, 0, 0, sw, sh);
  const out = document.createElement("canvas");
  out.width = W;
  out.height = H;
  const octx = out.getContext("2d")!;
  octx.imageSmoothingEnabled = smooth;
  if (smooth) octx.imageSmoothingQuality = "high";
  octx.drawImage(small, 0, 0, W, H);
  return out;
}

export function derivedLayers(
  source: CanvasImageSource & object,
  W: number,
  H: number,
): DerivedLayers {
  const hit = derivedCache.get(source);
  if (hit && hit.pixelate.width === W && hit.pixelate.height === H) return hit;
  const u = shotUnit(W, H);
  const layers = {
    pixelate: resample(source, W, H, Math.max(12, 20 * u), false),
    blur: resample(
      resample(source, W, H, Math.max(12, 24 * u), true),
      W,
      H,
      Math.max(6, 10 * u),
      true,
    ),
  };
  derivedCache.set(source, layers);
  return layers;
}

export function drawAnnotation(
  ctx: CanvasRenderingContext2D,
  a: AnnotationItem,
  W: number,
  H: number,
  derived: DerivedLayers | null,
) {
  const u = shotUnit(W, H);
  ctx.save();
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  if (a.kind === "arrow") {
    const g = arrowGeometry(a, W, H, u);
    ctx.strokeStyle = a.color;
    ctx.fillStyle = a.color;
    ctx.lineWidth = g.sw;
    ctx.beginPath();
    ctx.moveTo(g.x1, g.y1);
    ctx.lineTo(g.shaftEndX, g.shaftEndY);
    ctx.stroke();
    const [p0, p1, p2] = g.head;
    if (p0 && p1 && p2) {
      ctx.beginPath();
      ctx.moveTo(p0[0], p0[1]);
      ctx.lineTo(p1[0], p1[1]);
      ctx.lineTo(p2[0], p2[1]);
      ctx.closePath();
      ctx.lineWidth = g.sw * 0.5;
      ctx.fill();
      ctx.stroke();
    }
  } else if (a.kind === "rect") {
    const r = rectOf(a, W, H);
    ctx.strokeStyle = a.color;
    ctx.lineWidth = strokeOf(a, u);
    ctx.beginPath();
    ctx.roundRect(r.x, r.y, r.w, r.h, 8 * u);
    ctx.stroke();
  } else if (a.kind === "ellipse") {
    const e = ellipseOf(a, W, H);
    ctx.strokeStyle = a.color;
    ctx.lineWidth = strokeOf(a, u);
    ctx.beginPath();
    ctx.ellipse(e.cx, e.cy, e.rx, e.ry, 0, 0, Math.PI * 2);
    ctx.stroke();
  } else if (a.kind === "pen" && a.points?.length) {
    ctx.strokeStyle = a.color;
    ctx.lineWidth = strokeOf(a, u);
    ctx.beginPath();
    tracePen(ctx, a.points, W, H);
    ctx.stroke();
  } else if (a.kind === "highlight") {
    const r = rectOf(a, W, H);
    ctx.globalAlpha = 0.34;
    ctx.fillStyle = a.color;
    ctx.beginPath();
    ctx.roundRect(r.x, r.y, r.w, r.h, 4 * u);
    ctx.fill();
  } else if (a.kind === "spotlight") {
    const r = rectOf(a, W, H);
    ctx.fillStyle = "rgba(8, 8, 12, 0.56)";
    ctx.beginPath();
    ctx.rect(0, 0, W, H);
    ctx.roundRect(r.x, r.y, r.w, r.h, 10 * u);
    ctx.fill("evenodd");
    ctx.strokeStyle = "rgba(255, 255, 255, 0.28)";
    ctx.lineWidth = 1.5 * u;
    ctx.beginPath();
    ctx.roundRect(r.x, r.y, r.w, r.h, 10 * u);
    ctx.stroke();
  } else if (a.kind === "blur") {
    const r = rectOf(a, W, H);
    ctx.beginPath();
    ctx.roundRect(r.x, r.y, r.w, r.h, 6 * u);
    ctx.clip();
    const style = redactStyleOf(a);
    const layer = derived && style !== "solid" ? derived[style] : null;
    if (layer) {
      ctx.drawImage(layer, 0, 0, W, H);
    } else {
      ctx.fillStyle = style === "solid" ? REDACT_SOLID_FILL : "#1B1B1F";
      ctx.fillRect(r.x, r.y, r.w, r.h);
    }
  } else if (a.kind === "step") {
    const rad = stepRadius(u);
    const cx = a.x1 * W;
    const cy = a.y1 * H;
    ctx.beginPath();
    ctx.arc(cx, cy, rad, 0, Math.PI * 2);
    ctx.fillStyle = a.color;
    ctx.fill();
    ctx.lineWidth = 2.5 * u;
    ctx.strokeStyle = "#FFFFFF";
    ctx.stroke();
    ctx.fillStyle = inkOn(a.color);
    ctx.font = `700 ${Math.round(17 * u)}px ${FONT_STACK}`;
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(String(a.step_number ?? 1), cx, cy + u);
  } else if (a.kind === "text" && a.text) {
    const b = textBox(a, W, H, u);
    ctx.fillStyle = a.color;
    ctx.beginPath();
    ctx.roundRect(b.x, b.y, b.w, b.h, b.r);
    ctx.fill();
    ctx.fillStyle = inkOn(a.color);
    ctx.font = textFont(u);
    ctx.textAlign = "left";
    ctx.textBaseline = "middle";
    ctx.fillText(a.text, b.x + b.padX, b.y + b.h / 2 + u);
  }
  ctx.restore();
}

export function renderShotComposite(
  canvas: HTMLCanvasElement,
  project: ScreenshotProject,
  source: (CanvasImageSource & object) | null,
  targetW?: number,
  opts: { annotations?: "all" | "redactions" | "none" } = {},
) {
  const { W, H, pad, outW, outH } = shotGeometry(project);
  const scale = targetW ? targetW / outW : 1;
  canvas.width = Math.round(outW * scale);
  canvas.height = Math.round(outH * scale);
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  ctx.imageSmoothingQuality = "high";

  if (project.backdrop.kind !== "transparent") paintBackdrop(ctx, outW, outH, project.backdrop);

  const src = source ?? (!project.image_path ? demoArtwork(W, H) : null);
  const radius = Math.max(0, Math.min(project.frame.radius, W / 2, H / 2));

  ctx.save();
  if (project.frame.shadow > 0) {
    ctx.shadowColor = `rgba(0,0,0,${0.16 + project.frame.shadow * 0.45})`;
    ctx.shadowBlur = project.frame.shadow * 64 * scale;
    ctx.shadowOffsetY = project.frame.shadow * 22 * scale;
  }
  ctx.beginPath();
  ctx.roundRect(pad, pad, W, H, radius);
  ctx.fillStyle = "#FFFFFF";
  ctx.fill();
  ctx.restore();

  ctx.save();
  ctx.beginPath();
  ctx.roundRect(pad, pad, W, H, radius);
  ctx.clip();
  ctx.translate(pad, pad);
  const cropZoom = Math.max(1, Math.min(2.5, project.crop?.zoom ?? 1));
  const cropX = Math.max(-0.5, Math.min(0.5, project.crop?.x ?? 0));
  const cropY = Math.max(-0.5, Math.min(0.5, project.crop?.y ?? 0));
  const mode = opts.annotations ?? "all";

  // Draw redactions in source-image space BEFORE crop so cropping/zooming never uncovers redacted pixels.
  let sourceDerived: DerivedLayers | null = null;
  if (mode !== "none" && src && needsDerivedLayers(project.annotations)) {
    try {
      sourceDerived = derivedLayers(src, W, H);
    } catch {
      sourceDerived = null;
    }
  }
  if (cropZoom > 1.001) {
    ctx.save();
    const t = croppedTransform(W, H, cropZoom, cropX, cropY);
    ctx.translate(t.tx, t.ty);
    ctx.scale(t.zoom, t.zoom);
    ctx.translate(-W / 2, -H / 2);
    if (src) ctx.drawImage(src, 0, 0, W, H);
    if (mode !== "none") {
      for (const a of project.annotations) {
        if (a.kind === "blur") drawAnnotation(ctx, a, W, H, sourceDerived);
      }
    }
    ctx.restore();
    if (mode === "all") {
      for (const a of project.annotations) {
        if (a.kind === "blur") continue;
        drawAnnotation(ctx, a, W, H, null);
      }
    }
  } else {
    if (src) ctx.drawImage(src, 0, 0, W, H);
    if (mode !== "none") {
      for (const a of project.annotations) {
        if (mode === "redactions" && a.kind !== "blur") continue;
        drawAnnotation(ctx, a, W, H, sourceDerived);
      }
    }
  }
  ctx.restore();
}
