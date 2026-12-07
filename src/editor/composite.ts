import { drawCameraPlaceholder, drawDemoStudioFrame } from "../lib/artwork";
import { mediaUrl } from "../lib/bridge";
import watermarkUrl from "../../assets/watermark/shot-on-reaper.png";
import {
  BASE_CANVAS,
  baseLayout,
  isFixedAspect,
  layoutInputOf,
  liftClearOf,
  placeInSafe,
  type Rect,
  safeInsets,
  toEven,
  markRect,
} from "../lib/format";
import { monitorTransitionAt } from "../lib/monitorTransition";
import { activeAt, drawRedactions, type PictureSource, redactionsOf } from "./video/redactions";
import { reframeTrackFor, viewRectAt } from "../lib/reframe";
import {
  activeCaptionAt,
  type BubbleRect,
  cursorStyleAt,
  evaluateCamera,
  evaluateTransitionAt,
  gradientVector,
  webcamLayoutAt,
} from "../lib/spring";
import {
  type BackdropConfig,
  type CursorStyle,
  DEFAULT_CAPTION_STYLE,
  DEFAULT_WEBCAM,
  type FrameAspect,
  type VideoProject,
} from "../lib/types";

export interface CanvasSize {
  width: number;
  height: number;
}

type FixedAspect = Exclude<FrameAspect, "auto">;

export const CANVAS_SIZES: Record<FixedAspect, CanvasSize> = BASE_CANVAS;

export { BROWSER_BAR_RATIO } from "../lib/format";

export function resolveCanvasSize(
  aspect: string | null | undefined,
  sourceW: number,
  sourceH: number,
): CanvasSize {
  if (isFixedAspect(aspect)) return { ...CANVAS_SIZES[aspect] };
  return { width: toEven(sourceW), height: toEven(sourceH) };
}

export function browserBarHeight(frameW: number): number {
  return Math.round(frameW * 0.026);
}

export interface OutputGeometry {
  outW: number;
  outH: number;
  pad: number;
  frameX: number;
  frameY: number;
  frameW: number;
  frameH: number;
  barH: number;
  view: [number, number];
  camera: Rect | null;
  safe: Rect;
  safeActive: boolean;
}

export function outputGeometry(
  p: Pick<VideoProject, "width" | "height" | "frame"> &
    Partial<Pick<VideoProject, "webcam" | "format">>,
): OutputGeometry {
  const l = baseLayout(layoutInputOf({ ...p, width: p.width || 1920, height: p.height || 1080 }));
  return {
    outW: l.outW,
    outH: l.outH,
    pad: l.pad,
    frameX: l.frame.x,
    frameY: l.frame.y,
    frameW: l.frame.w,
    frameH: l.frame.h,
    barH: l.barH,
    view: l.view,
    camera: l.camera,
    safe: l.safe,
    safeActive: safeInsets(p.format) !== null,
  };
}

let watermarkImage: { img: HTMLImageElement; ready: boolean } | null = null;

function getWatermarkImage(): HTMLImageElement | null {
  if (typeof Image === "undefined") return null;
  if (!watermarkImage) {
    const img = new Image();
    const entry = { img, ready: false };
    watermarkImage = entry;
    img.addEventListener(
      "load",
      () => {
        entry.ready = true;
        for (const listener of backdropListeners) listener();
      },
      { once: true },
    );
    img.src = watermarkUrl;
  }
  return watermarkImage.ready ? watermarkImage.img : null;
}

export function drawWatermark(ctx: Ctx2D, mark: Rect) {
  const img = getWatermarkImage();
  if (!img) return;
  ctx.save();
  ctx.globalAlpha = 1;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(img, mark.x, mark.y, mark.w, mark.h);
  ctx.restore();
}

const TRAFFIC_LIGHTS = ["#FF5F57", "#FEBC2E", "#28C840"];

type Ctx2D = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

export interface BrowserChrome {
  light: boolean;
  base: string;
  divider: string;
  pill: string;
}

const DARK_CHROME: BrowserChrome = {
  light: false,
  base: "#1C1C1F",
  divider: "rgba(255,255,255,0.08)",
  pill: "rgba(255,255,255,0.07)",
};

const LIGHT_CHROME: BrowserChrome = {
  light: true,
  base: "#EBEBEF",
  divider: "rgba(0,0,0,0.08)",
  pill: "rgba(0,0,0,0.07)",
};

function hexLuminance(hex: string): number | null {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (!m?.[1]) return null;
  const n = Number.parseInt(m[1], 16);
  return (0.2126 * ((n >> 16) & 255) + 0.7152 * ((n >> 8) & 255) + 0.0722 * (n & 255)) / 255;
}

export function browserChromeFor(b: Pick<BackdropConfig, "color_a">): BrowserChrome {
  return (hexLuminance(b.color_a) ?? 0) > 0.65 ? LIGHT_CHROME : DARK_CHROME;
}

function drawBrowserBar(
  ctx: Ctx2D,
  x: number,
  y: number,
  w: number,
  h: number,
  radius: number,
  chrome: BrowserChrome,
  k: number,
) {
  const snap = (v: number) => Math.round(v * k) / k;
  ctx.beginPath();
  ctx.roundRect(x, y, w, h, [radius, radius, 0, 0]);
  ctx.fillStyle = chrome.base;
  ctx.fill();
  ctx.fillStyle = chrome.divider;
  ctx.fillRect(x, snap(y + h) - 1 / k, w, 1 / k);
  const dot = h * 0.13;
  const cy = y + h / 2;
  TRAFFIC_LIGHTS.forEach((color, i) => {
    ctx.beginPath();
    ctx.arc(x + Math.max(h * 0.62, radius * 0.7) + i * dot * 3.4, cy, dot, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
  });
  const pillH = snap(h * 0.56);
  const pillW = snap(Math.min(w * 0.42, pillH * 18));
  ctx.beginPath();
  ctx.roundRect(snap(x + (w - pillW) / 2), snap(cy - pillH / 2), pillW, pillH, pillH / 2);
  ctx.fillStyle = chrome.pill;
  ctx.fill();
}

let halftoneTile: HTMLCanvasElement | null = null;

function getHalftoneTile(): HTMLCanvasElement | null {
  if (typeof document === "undefined") return null;
  if (halftoneTile) return halftoneTile;
  const tile = document.createElement("canvas");
  tile.width = 16;
  tile.height = 16;
  const tctx = tile.getContext("2d");
  if (!tctx) return null;
  tctx.fillStyle = "rgba(10, 10, 14, 0.14)";
  tctx.beginPath();
  tctx.arc(4, 4, 1.5, 0, Math.PI * 2);
  tctx.arc(12, 12, 1.5, 0, Math.PI * 2);
  tctx.fill();
  tctx.fillStyle = "rgba(255, 255, 255, 0.09)";
  tctx.beginPath();
  tctx.arc(12, 4, 1.0, 0, Math.PI * 2);
  tctx.arc(4, 12, 1.0, 0, Math.PI * 2);
  tctx.fill();
  halftoneTile = tile;
  return tile;
}

const backdropImages = new Map<string, { img: HTMLImageElement; ready: boolean }>();
const backdropListeners = new Set<() => void>();
const blurredBackdrops = new Map<string, Surface>();

const BACKDROP_IMAGE_CAP = 8;
const BLURRED_BACKDROP_CAP = 3;

function getBlurredBackdrop(
  url: string,
  img: HTMLImageElement,
  w: number,
  h: number,
  blurPx: number,
): Surface | null {
  const cw = Math.max(2, Math.round(w));
  const ch = Math.max(2, Math.round(h));
  const key = `${url}|${cw}x${ch}|${blurPx}`;
  const existing = blurredBackdrops.get(key);
  if (existing) {
    blurredBackdrops.delete(key);
    blurredBackdrops.set(key, existing);
    return existing;
  }
  const surface = createSurface(cw, ch);
  const sctx = surface ? surfaceContext(surface) : null;
  if (!surface || !sctx || !("filter" in sctx)) return null;
  const scale = Math.max(cw / img.naturalWidth, ch / img.naturalHeight);
  const dw = img.naturalWidth * scale;
  const dh = img.naturalHeight * scale;
  sctx.filter = `blur(${blurPx}px)`;
  sctx.drawImage(img, (cw - dw) / 2, (ch - dh) / 2, dw, dh);
  while (blurredBackdrops.size >= BLURRED_BACKDROP_CAP) {
    const oldest = blurredBackdrops.keys().next().value;
    if (oldest === undefined) break;
    blurredBackdrops.delete(oldest);
  }
  blurredBackdrops.set(key, surface);
  return surface;
}

export function onBackdropImageReady(listener: () => void): () => void {
  backdropListeners.add(listener);
  return () => {
    backdropListeners.delete(listener);
  };
}

function getBackdropImage(path: string | null | undefined): HTMLImageElement | null {
  if (!path || typeof Image === "undefined") return null;
  const url = mediaUrl(path);
  if (!url) return null;
  let entry = backdropImages.get(url);
  if (entry) {
    backdropImages.delete(url);
    backdropImages.set(url, entry);
  } else {
    const img = new Image();
    img.crossOrigin = "anonymous";
    const created = { img, ready: false };
    entry = created;
    img.addEventListener(
      "load",
      () => {
        created.ready = true;
        for (const listener of backdropListeners) listener();
      },
      { once: true },
    );
    img.src = url;
    while (backdropImages.size >= BACKDROP_IMAGE_CAP) {
      const oldest = backdropImages.keys().next().value;
      if (oldest === undefined) break;
      backdropImages.delete(oldest);
    }
    backdropImages.set(url, entry);
  }
  return entry.ready && entry.img.naturalWidth > 0 ? entry.img : null;
}

export function whenBackdropReady(b: BackdropConfig, timeoutMs = 3000): Promise<void> {
  if (b.kind !== "image" || getBackdropImage(b.image_path)) return Promise.resolve();
  const url = mediaUrl(b.image_path);
  const entry = url ? backdropImages.get(url) : undefined;
  if (!entry) return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      window.clearTimeout(timer);
      resolve();
    };
    const timer = window.setTimeout(done, timeoutMs);
    entry.img.addEventListener("load", done, { once: true });
    entry.img.addEventListener("error", done, { once: true });
  });
}

export function paintBackdrop(ctx: Ctx2D, w: number, h: number, b: BackdropConfig) {
  if (b.kind === "image") {
    const img = getBackdropImage(b.image_path);
    if (img) {
      const blurPx = Math.round(Math.max(0, Math.min(1, b.image_blur ?? 0)) * 28);
      const url = mediaUrl(b.image_path) ?? "";
      const m = ctx.getTransform();
      const px = Math.max(0.05, Math.hypot(m.a, m.b));
      const cachedBlur =
        blurPx > 0
          ? getBlurredBackdrop(url, img, w * px, h * px, Math.max(1, Math.round(blurPx * px)))
          : null;
      if (cachedBlur) {
        ctx.drawImage(cachedBlur, 0, 0, w, h);
      } else {
        const scale = Math.max(w / img.naturalWidth, h / img.naturalHeight);
        const dw = img.naturalWidth * scale;
        const dh = img.naturalHeight * scale;
        ctx.save();
        if (blurPx > 0 && "filter" in ctx) {
          ctx.filter = `blur(${blurPx}px)`;
        }
        ctx.drawImage(img, (w - dw) / 2, (h - dh) / 2, dw, dh);
        ctx.restore();
      }
    } else {
      ctx.fillStyle = b.color_a || "#18181B";
      ctx.fillRect(0, 0, w, h);
    }
  } else if (b.kind === "solid" || b.kind === "transparent") {
    ctx.fillStyle = b.kind === "solid" ? b.color_a : "#111113";
    ctx.fillRect(0, 0, w, h);
  } else {
    const [x0, y0, x1, y1] = gradientVector(w, h, b.angle);
    const g = ctx.createLinearGradient(x0, y0, x1, y1);
    g.addColorStop(0, b.color_a);
    g.addColorStop(0.52, b.color_b);
    g.addColorStop(1, b.color_c);
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, w, h);
  }

  if (b.halftone) {
    const tile = getHalftoneTile();
    if (tile) {
      const pattern = ctx.createPattern(tile, "repeat");
      if (pattern) {
        ctx.save();
        ctx.fillStyle = pattern;
        ctx.fillRect(0, 0, w, h);
        ctx.restore();
      }
    }
  }
}

export function webcamRectAt(project: VideoProject, tMs: number): BubbleRect | null {
  const wc = project.webcam ?? DEFAULT_WEBCAM;
  if (!wc.enabled) return null;
  const geo = outputGeometry(project);
  if (geo.camera) return null;
  const cam = evaluateCamera(tMs, project.zooms, [], [], false);
  const layout = webcamLayoutAt(geo.outW, geo.outH, wc, tMs, cam.scale, {
    safe: geo.safeActive ? geo.safe : null,
  });
  if (layout.opacity <= 0.005) return null;
  return { x: layout.x, y: layout.y, size: Math.min(layout.w, layout.h) };
}

function drawCursor(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  s: number,
  style: CursorStyle = "default",
) {
  ctx.save();
  ctx.translate(x, y);
  ctx.scale(s, s);
  if (style === "dot") {
    ctx.beginPath();
    ctx.arc(0, 0, 9, 0, Math.PI * 2);
    ctx.fillStyle = "rgba(20,20,26,0.42)";
    ctx.fill();
    ctx.lineWidth = 1.6;
    ctx.strokeStyle = "#FFFFFF";
    ctx.stroke();
    ctx.beginPath();
    ctx.arc(0, 0, 2.6, 0, Math.PI * 2);
    ctx.fillStyle = "#FFFFFF";
    ctx.fill();
    ctx.restore();
    return;
  }
  ctx.shadowColor = "rgba(0,0,0,0.35)";
  ctx.shadowBlur = 6 * s;
  ctx.shadowOffsetY = 1.5 * s;
  ctx.beginPath();
  if (style === "ibeam") {
    ctx.moveTo(-4.2, -9.5);
    ctx.lineTo(4.2, -9.5);
    ctx.moveTo(0, -9.5);
    ctx.lineTo(0, 9.5);
    ctx.moveTo(-4.2, 9.5);
    ctx.lineTo(4.2, 9.5);
    ctx.lineCap = "round";
    ctx.lineWidth = 3.2;
    ctx.strokeStyle = "#FFFFFF";
    ctx.stroke();
    ctx.shadowColor = "transparent";
    ctx.lineWidth = 1.6;
    ctx.strokeStyle = "#0A0A0A";
    ctx.stroke();
    ctx.restore();
    return;
  }
  if (style === "pointer") {
    ctx.roundRect(-2.1, 0.2, 4.2, 13, 2.1);
    ctx.roundRect(2.3, 6.2, 3.8, 7.6, 1.9);
    ctx.roundRect(6.1, 7.2, 3.6, 7.2, 1.8);
    ctx.roundRect(9.7, 8.8, 3.2, 6.6, 1.6);
    ctx.roundRect(-2.8, 10.6, 14.4, 10.8, 4.2);
  } else {
    ctx.moveTo(0, 0);
    ctx.lineTo(0, 20);
    ctx.lineTo(5.2, 15.2);
    ctx.lineTo(8.8, 23);
    ctx.lineTo(12.2, 21.5);
    ctx.lineTo(8.6, 13.8);
    ctx.lineTo(15.2, 13.8);
    ctx.closePath();
  }
  ctx.fillStyle = "#0A0A0A";
  ctx.fill();
  ctx.shadowColor = "transparent";
  ctx.lineWidth = 1.6;
  ctx.strokeStyle = "#FFFFFF";
  ctx.lineJoin = "round";
  ctx.stroke();
  ctx.restore();
}

export interface CompositeMedia {
  video?: HTMLVideoElement | null;
  /**
   * A still of the screen (a filmstrip tile) drawn in place of the video. `atMs` is the
   * moment the still shows; a redaction active then or at the drawn time is drawn solid.
   */
  still?: {
    source: CanvasImageSource;
    region: [number, number, number, number];
    atMs?: number;
  } | null;
  webcam?: HTMLVideoElement | null;
  monitors?: Record<string, HTMLVideoElement | null>;
}

function isReady(v: HTMLVideoElement | null | undefined): v is HTMLVideoElement {
  return Boolean(v && v.readyState >= 2 && v.videoWidth > 0);
}

type Region = [number, number, number, number];

interface Packed {
  source: CanvasImageSource;
  screen: Region;
  camera: Region;
}

/** The screen and camera regions when `v` is the project's packed preview, else null. */
function packedRegions(
  project: VideoProject,
  v: HTMLVideoElement | null | undefined,
): (Packed & { video: HTMLVideoElement }) | null {
  const p = project.preview_video;
  if (project.demo_mode || !p || !isReady(v)) return null;
  if (v.videoWidth !== p.width || v.videoHeight !== p.height) return null;
  return { video: v, source: v, screen: p.screen, camera: p.camera };
}

/** One decoded frame of a playing video, so two regions drawn from it share a frame. */
function snapshot(v: HTMLVideoElement): VideoFrame | null {
  if (typeof VideoFrame === "undefined") return null;
  try {
    return new VideoFrame(v);
  } catch {
    return null;
  }
}

/** The camera frame to draw: a live camera first, then the packed preview, then the camera file. */
function cameraSource(
  webcam: HTMLVideoElement | null | undefined,
  packed: Packed | null,
): { el: CanvasImageSource; region: Region } | null {
  if (isReady(webcam) && (webcam.srcObject || !packed))
    return { el: webcam, region: [0, 0, webcam.videoWidth, webcam.videoHeight] };
  return packed ? { el: packed.source, region: packed.camera } : null;
}

/** A `w`×`h` picture fitted and centred in `W`×`H`, as `[x, y, w, h]`. */
export function containedRect(w: number, h: number, W: number, H: number) {
  const s = Math.min(W / Math.max(1, w), H / Math.max(1, h));
  return [(W - w * s) / 2, (H - h * s) / 2, w * s, h * s] as [number, number, number, number];
}

function drawContained(
  ctx: CanvasRenderingContext2D,
  v: HTMLVideoElement,
  W: number,
  H: number,
): [number, number, number, number] {
  const rect = containedRect(v.videoWidth, v.videoHeight, W, H);
  ctx.drawImage(v, ...rect);
  return rect;
}

const wholeVideo = (v: HTMLVideoElement): PictureSource => ({
  el: v,
  region: [0, 0, v.videoWidth, v.videoHeight],
});

function drawMonitorLayers(
  ctx: CanvasRenderingContext2D,
  project: VideoProject,
  tMs: number,
  monitors: Record<string, HTMLVideoElement | null>,
  W: number,
  H: number,
): boolean {
  const frame = monitorTransitionAt(project, tMs);
  if (!frame) return false;
  let drew = false;
  const tracks = new Map((project.monitor_tracks ?? []).map((t) => [t.name, t]));
  for (const layer of frame.layers) {
    const v = monitors[layer.monitor];
    if (!isReady(v) || layer.alpha <= 0.001) continue;
    ctx.save();
    ctx.globalAlpha *= drew ? layer.alpha : 1;
    ctx.fillStyle = "#000";
    ctx.fillRect(0, 0, W, H);
    ctx.translate(layer.dx * W, layer.dy * H);
    const rect = drawContained(ctx, v, W, H);
    const live = activeAt(redactionsOf(project), tMs, layer.monitor);
    if (live.length > 0) {
      const track = tracks.get(layer.monitor);
      const [recW, recH] = track ? [track.width, track.height] : [v.videoWidth, v.videoHeight];
      drawRedactions(ctx, live, rect, recW, recH, wholeVideo(v));
    }
    ctx.restore();
    drew = true;
  }
  return drew;
}

/**
 * The recording as captured, letterboxed on black: the "before" of an A/B compare. The
 * take's redactions stay on; the compare is of effects, not privacy.
 */
export function drawRawFrame(
  canvas: HTMLCanvasElement,
  video: HTMLVideoElement | null,
  project: Pick<VideoProject, "annotations" | "fps" | "width" | "height">,
  tMs: number,
) {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  ctx.save();
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.globalAlpha = 1;
  ctx.fillStyle = "#000";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  if (isReady(video)) {
    const rect = drawContained(ctx, video, canvas.width, canvas.height);
    const live = activeAt(redactionsOf(project), tMs);
    drawRedactions(ctx, live, rect, project.width, project.height, wholeVideo(video));
  }
  ctx.restore();
}

type Surface = OffscreenCanvas | HTMLCanvasElement;

interface StaticLayer {
  key: string;
  surface: Surface;
}

const staticLayers = new WeakMap<HTMLCanvasElement, StaticLayer>();

export function staticLayerKey(
  project: Pick<VideoProject, "width" | "height" | "frame" | "backdrop"> &
    Partial<Pick<VideoProject, "webcam" | "format">>,
  pixelW: number,
  pixelH: number,
  geo: OutputGeometry = outputGeometry(project),
): string {
  const { backdrop: b, frame: f } = project;
  return [
    pixelW,
    pixelH,
    project.width,
    project.height,
    project.format ?? "",
    geo.outW,
    geo.outH,
    geo.frameX,
    geo.frameY,
    geo.frameW,
    geo.frameH,
    geo.barH,
    b.kind,
    b.color_a,
    b.color_b,
    b.color_c,
    b.angle,
    b.halftone ? 1 : 0,
    b.image_path ?? "",
    b.image_blur ?? 0,
    b.kind === "image" && getBackdropImage(b.image_path) ? 1 : 0,
    f.aspect,
    f.padding,
    f.radius,
    f.shadow,
    f.tilt ?? 0,
    f.pitch ?? 0,
    f.yaw ?? 0,
    f.roll ?? 0,
    f.browser_bar ? 1 : 0,
    f.reframe ?? "fit",
    project.webcam?.enabled && project.webcam.layout === "stack" ? 1 : 0,
  ].join("|");
}

function createSurface(w: number, h: number): Surface | null {
  if (typeof OffscreenCanvas === "function") return new OffscreenCanvas(w, h);
  if (typeof document === "undefined") return null;
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  return c;
}

function surfaceContext(s: Surface): Ctx2D | null {
  return "convertToBlob" in s ? s.getContext("2d") : s.getContext("2d");
}

function paintStaticLayer(
  ctx: Ctx2D,
  project: VideoProject,
  geo: OutputGeometry,
  k: number,
  radius: number,
  alpha: number,
) {
  const { outW, outH, frameX: fx, frameY: fy, frameW: W, frameH: H, barH } = geo;
  paintBackdrop(ctx, outW, outH, project.backdrop);
  ctx.save();
  ctx.globalAlpha = alpha;
  if (project.frame.shadow > 0) {
    ctx.shadowColor = `rgba(0,0,0,${0.18 + project.frame.shadow * 0.5})`;
    ctx.shadowBlur = project.frame.shadow * 64 * k;
    ctx.shadowOffsetY = project.frame.shadow * 22 * k;
  }
  ctx.beginPath();
  ctx.roundRect(fx, fy - barH, W, H + barH, radius);
  ctx.fillStyle = "#000";
  ctx.fill();
  ctx.restore();

  if (barH > 0) {
    ctx.save();
    ctx.globalAlpha = alpha;
    drawBrowserBar(ctx, fx, fy - barH, W, barH, radius, browserChromeFor(project.backdrop), k);
    ctx.restore();
  }
}

function blitStaticLayer(
  canvas: HTMLCanvasElement,
  ctx: CanvasRenderingContext2D,
  project: VideoProject,
  geo: OutputGeometry,
  k: number,
  radius: number,
): boolean {
  const key = staticLayerKey(project, canvas.width, canvas.height, geo);
  let layer = staticLayers.get(canvas);
  if (layer?.key !== key) {
    const surface = layer?.surface ?? createSurface(canvas.width, canvas.height);
    const sctx = surface ? surfaceContext(surface) : null;
    if (!surface || !sctx) return false;
    if (surface.width !== canvas.width || surface.height !== canvas.height) {
      surface.width = canvas.width;
      surface.height = canvas.height;
    }
    sctx.setTransform(1, 0, 0, 1, 0, 0);
    sctx.clearRect(0, 0, surface.width, surface.height);
    sctx.setTransform(k, 0, 0, k, 0, 0);
    sctx.imageSmoothingQuality = "high";
    paintStaticLayer(sctx, project, geo, k, radius, 1);
    layer = { key, surface };
    staticLayers.set(canvas, layer);
  }
  ctx.save();
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.drawImage(layer.surface, 0, 0);
  ctx.restore();
  return true;
}

let webcamEdgeSurface: Surface | null = null;

const EDGE_STOPS = 8;
const EDGE_REACH = 1.5;

function smoothstep(lo: number, hi: number, x: number): number {
  const t = Math.max(0, Math.min(1, (x - lo) / (hi - lo)));
  return t * t * (3 - 2 * t);
}

function blurWebcamEdge(
  canvas: HTMLCanvasElement,
  ctx: CanvasRenderingContext2D,
  box: { x: number; y: number; w: number; h: number },
  corner: number,
  k: number,
  amount: number,
) {
  const sx = Math.max(0, Math.floor(box.x * k));
  const sy = Math.max(0, Math.floor(box.y * k));
  const sw = Math.min(canvas.width - sx, Math.ceil(box.w * k));
  const sh = Math.min(canvas.height - sy, Math.ceil(box.h * k));
  if (sw < 2 || sh < 2) return;
  webcamEdgeSurface ??= createSurface(sw, sh);
  const surface = webcamEdgeSurface;
  const sctx = surface ? surfaceContext(surface) : null;
  if (!surface || !sctx || !("filter" in sctx)) return;
  if (surface.width !== sw || surface.height !== sh) {
    surface.width = sw;
    surface.height = sh;
  }
  sctx.setTransform(1, 0, 0, 1, 0, 0);
  sctx.globalCompositeOperation = "copy";
  sctx.filter = `blur(${Math.max(0.5, amount * 0.018 * sw).toFixed(2)}px)`;
  sctx.drawImage(canvas, sx, sy, sw, sh, 0, 0, sw, sh);
  sctx.filter = "none";
  sctx.globalCompositeOperation = "destination-in";
  const rx = sw / 2;
  const ry = sh / 2 / 0.85;
  sctx.translate(rx, sh / 2);
  sctx.scale(1, ry / rx);
  const mask = sctx.createRadialGradient(0, 0, 0, 0, 0, rx * EDGE_REACH);
  for (let i = 0; i <= EDGE_STOPS; i++) {
    const r = (i / EDGE_STOPS) * EDGE_REACH;
    mask.addColorStop(i / EDGE_STOPS, `rgba(0,0,0,${smoothstep(0.55, 1.05, r) * amount})`);
  }
  sctx.fillStyle = mask;
  sctx.fillRect(-rx * EDGE_REACH, -rx * EDGE_REACH, rx * 2 * EDGE_REACH, rx * 2 * EDGE_REACH);
  sctx.setTransform(1, 0, 0, 1, 0, 0);
  sctx.globalCompositeOperation = "source-over";

  ctx.save();
  ctx.beginPath();
  ctx.roundRect(box.x, box.y, box.w, box.h, corner);
  ctx.clip();
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.drawImage(surface, sx, sy);
  ctx.restore();
}

export interface CompositeOptions {
  watermark?: boolean;
}

export interface TiltAffine {
  a: number;
  b: number;
  c: number;
  d: number;
  cx: number;
  cy: number;
}

export function frameTiltAt(
  project: Pick<VideoProject, "frame">,
  geo: OutputGeometry,
  cam: { scale: number; centerX: number; centerY: number },
): TiltAffine | null {
  const tilt = Math.max(0, Math.min(1, project.frame.tilt ?? 0));
  const pitch = Math.max(-35, Math.min(35, project.frame.pitch ?? 0));
  const yaw = Math.max(-35, Math.min(35, project.frame.yaw ?? 0));
  const roll = Math.max(-20, Math.min(20, project.frame.roll ?? 0));
  if (tilt <= 0.001 && Math.abs(pitch) <= 0.05 && Math.abs(yaw) <= 0.05 && Math.abs(roll) <= 0.05) {
    return null;
  }
  const lift = Math.min(1.5, Math.max(0, cam.scale - 1));
  const focusOffX = (cam.centerX - 0.5) * lift;
  const focusOffY = (cam.centerY - 0.5) * lift;
  const pr = (pitch * Math.PI) / 180;
  const yr = (yaw * Math.PI) / 180;
  const rr = (roll * Math.PI) / 180;
  const sx = Math.cos(yr) * (1 - tilt * 0.025);
  const sy = Math.cos(pr) * (1 - tilt * 0.032);
  const skewY = Math.sin(yr) * 0.14 + tilt * (-0.022 * focusOffX);
  const skewX = -Math.sin(pr) * 0.12 + tilt * (0.018 - 0.02 * focusOffY);
  const cr = Math.cos(rr);
  const sr = Math.sin(rr);
  return {
    a: cr * sx - sr * skewY,
    b: sr * sx + cr * skewY,
    c: cr * skewX - sr * sy,
    d: sr * skewX + cr * sy,
    cx: geo.frameX + geo.frameW / 2,
    cy: geo.frameY + geo.frameH / 2,
  };
}

function applyTilt(ctx: Ctx2D, t: TiltAffine) {
  ctx.translate(t.cx, t.cy);
  ctx.transform(t.a, t.b, t.c, t.d, 0, 0);
  ctx.translate(-t.cx, -t.cy);
}

export function untiltPoint(t: TiltAffine | null, x: number, y: number): { x: number; y: number } {
  if (!t) return { x, y };
  const det = t.a * t.d - t.b * t.c;
  if (Math.abs(det) < 1e-9) return { x, y };
  const dx = x - t.cx;
  const dy = y - t.cy;
  return {
    x: t.cx + (t.d * dx - t.c * dy) / det,
    y: t.cy + (-t.b * dx + t.a * dy) / det,
  };
}

/**
 * How the recorded picture is placed at `tMs`: the camera, the reframe crop and the tilt
 * the stage draws with. A point `(x, y)` of the `fullW`×`fullH` picture lands, before the
 * tilt, at `frame centre + scale × (x − u0·fullW − focusX, y − v0·fullH − focusY)`.
 */
export function pictureSceneAt(project: VideoProject, tMs: number, geo: OutputGeometry) {
  const { frameW: W, frameH: H } = geo;
  const samples = project.telemetry?.samples ?? [];
  const keys = project.telemetry?.keystrokes ?? [];
  const cam = evaluateCamera(tMs, project.zooms, samples, keys, project.smooth_cursor);
  const tr = evaluateTransitionAt(tMs, project.trim, project.transition);
  const [u0, v0, vw, vh] =
    geo.view[0] < 1 || geo.view[1] < 1
      ? viewRectAt(
          reframeTrackFor(
            project.trim.start_ms,
            project.trim.end_ms,
            project.zooms,
            samples,
            geo.view,
          ),
          tMs,
          geo.view,
        )
      : [0, 0, 1, 1];
  const scale = Math.max(1, cam.scale * tr.zoomBoost);
  const halfW = W / (2 * scale);
  const halfH = H / (2 * scale);
  return {
    cam,
    tr,
    tiltAffine: frameTiltAt(project, geo, cam),
    scale,
    u0,
    v0,
    fullW: W / vw,
    fullH: H / vh,
    focusX: Math.max(halfW, Math.min(W - halfW, ((cam.centerX - u0) / vw) * W)),
    focusY: Math.max(halfH, Math.min(H - halfH, ((cam.centerY - v0) / vh) * H)),
  };
}

export type PictureScene = ReturnType<typeof pictureSceneAt>;

export function drawVideoComposite(
  canvas: HTMLCanvasElement,
  project: VideoProject,
  tMs: number,
  media: CompositeMedia = {},
  options: CompositeOptions = {},
) {
  const regions = packedRegions(project, media.video);
  const frame = regions ? snapshot(regions.video) : null;
  try {
    paintComposite(
      canvas,
      project,
      tMs,
      media,
      options,
      regions && { ...regions, source: frame ?? regions.video },
    );
  } finally {
    frame?.close();
  }
}

function paintComposite(
  canvas: HTMLCanvasElement,
  project: VideoProject,
  tMs: number,
  media: CompositeMedia,
  options: CompositeOptions,
  packed: Packed | null,
) {
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const geo = outputGeometry(project);
  const { outW, outH, frameX: fx, frameY: fy, frameW: W, frameH: H, barH } = geo;
  const k = canvas.width / outW;
  ctx.setTransform(k, 0, 0, k, 0, 0);
  ctx.imageSmoothingQuality = "high";

  const samples = project.telemetry?.samples ?? [];
  const scene = pictureSceneAt(project, tMs, geo);
  const { cam, tr, tiltAffine, fullW, fullH } = scene;
  const alpha = tr.sceneAlpha;
  const tilt = tiltAffine ? Math.max(0, Math.min(1, project.frame.tilt ?? 0)) : 0;
  const radius = Math.max(0, Math.min(project.frame.radius, W / 2, H / 2));

  if (alpha < 0.999 || tilt > 0.001 || !blitStaticLayer(canvas, ctx, project, geo, k, radius)) {
    if (tilt > 0.001) {
      paintBackdrop(ctx, outW, outH, project.backdrop);
    } else {
      paintStaticLayer(ctx, project, geo, k, radius, alpha);
    }
  }

  ctx.save();
  if (tiltAffine) {
    applyTilt(ctx, tiltAffine);
    ctx.save();
    ctx.globalAlpha = alpha;
    if (project.frame.shadow > 0) {
      ctx.shadowColor = `rgba(0,0,0,${0.18 + project.frame.shadow * 0.5})`;
      ctx.shadowBlur = project.frame.shadow * 64 * k;
      ctx.shadowOffsetY = project.frame.shadow * 22 * k;
    }
    ctx.beginPath();
    ctx.roundRect(fx, fy - barH, W, H + barH, radius);
    ctx.fillStyle = "#000";
    ctx.fill();
    ctx.restore();
    if (barH > 0) {
      ctx.save();
      ctx.globalAlpha = alpha;
      drawBrowserBar(ctx, fx, fy - barH, W, barH, radius, browserChromeFor(project.backdrop), k);
      ctx.restore();
    }
  }
  ctx.globalAlpha = alpha;
  ctx.beginPath();
  ctx.roundRect(fx, fy, W, H, barH > 0 ? [0, 0, radius, radius] : radius);
  ctx.clip();

  ctx.translate(fx + W / 2, fy + H / 2);
  ctx.scale(scene.scale, scene.scale);
  ctx.translate(-scene.focusX - scene.u0 * fullW, -scene.focusY - scene.v0 * fullH);

  const vid = media.video;
  const drewMonitors =
    !project.demo_mode && media.monitors
      ? drawMonitorLayers(ctx, project, tMs, media.monitors, fullW, fullH)
      : false;
  if (drewMonitors) {
    ctx.globalAlpha = alpha;
  } else if (packed) {
    const [sx, sy, sw, sh] = packed.screen;
    ctx.drawImage(packed.source, sx, sy, sw, sh, 0, 0, fullW, fullH);
  } else if (media.still) {
    const [sx, sy, sw, sh] = media.still.region;
    ctx.drawImage(media.still.source, sx, sy, sw, sh, 0, 0, fullW, fullH);
  } else if (isReady(vid) && !project.demo_mode) {
    ctx.drawImage(vid, 0, 0, fullW, fullH);
  } else if (project.demo_mode) {
    drawDemoStudioFrame(ctx, fullW, fullH, tMs);
  } else {
    ctx.fillStyle = "#0B0B0D";
    ctx.fillRect(0, 0, fullW, fullH);
  }
  if (!drewMonitors) {
    const reds = redactionsOf(project);
    const stillAt = media.still?.atMs;
    const live =
      stillAt === undefined
        ? activeAt(reds, tMs)
        : reds.filter((r) => activeAt([r], tMs).length > 0 || activeAt([r], stillAt).length > 0);
    const source: PictureSource | null = packed
      ? { el: packed.source, region: packed.screen }
      : !media.still && isReady(vid)
        ? wholeVideo(vid)
        : null;
    drawRedactions(ctx, live, [0, 0, fullW, fullH], project.width, project.height, source);
  }

  if (samples.length > 0) {
    const cx = cam.cursorX * fullW;
    const cy = cam.cursorY * fullH;
    const unit = H / 1080;
    if (project.click_ripples && cam.rippleProgress !== null) {
      const p = cam.rippleProgress;
      const eased = 1 - (1 - p) ** 3;
      ctx.save();
      ctx.strokeStyle = `rgba(255,255,255,${(1 - p) * 0.85})`;
      ctx.fillStyle = `rgba(255,255,255,${(1 - p) * 0.14})`;
      ctx.lineWidth = 2 * unit;
      ctx.beginPath();
      ctx.arc(cx, cy, (8 + eased * 26) * unit * project.cursor_scale, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
      ctx.restore();
    }
    if (!project.cursor_baked_in && cam.cursorOpacity > 0.01) {
      ctx.save();
      ctx.globalAlpha = alpha * cam.cursorOpacity;
      drawCursor(
        ctx,
        cx,
        cy,
        unit * 1.45 * project.cursor_scale * cam.cursorClickScale,
        cursorStyleAt(tMs, samples, project.cursor_style),
      );
      ctx.restore();
    }
  }
  ctx.restore();

  if (tiltAffine) {
    ctx.save();
    applyTilt(ctx, tiltAffine);
    ctx.globalAlpha = alpha * 0.16 * tilt;
    ctx.strokeStyle = "#FFFFFF";
    ctx.lineWidth = Math.max(1, 1.4 / k);
    ctx.beginPath();
    ctx.roundRect(fx, fy - barH, W, H + barH, radius);
    ctx.stroke();
    ctx.restore();
  }

  const wc = project.webcam ?? DEFAULT_WEBCAM;
  if (wc.enabled) {
    const wl = webcamLayoutAt(outW, outH, wc, tMs, cam.scale, {
      safe: geo.safeActive ? geo.safe : null,
      panel: geo.camera,
      panelRadius: project.frame.radius,
    });
    if (wl.opacity > 0.005) {
      const corner = Math.min(wl.radius, wl.w / 2, wl.h / 2);
      ctx.save();
      ctx.globalAlpha = alpha * wl.opacity;
      ctx.shadowColor = "rgba(0,0,0,0.4)";
      ctx.shadowBlur = 24 * k;
      ctx.shadowOffsetY = 8 * k;
      ctx.beginPath();
      ctx.roundRect(wl.x, wl.y, wl.w, wl.h, corner);
      ctx.fillStyle = "#151517";
      ctx.fill();
      ctx.restore();

      ctx.save();
      ctx.globalAlpha = alpha * wl.opacity;
      ctx.beginPath();
      ctx.roundRect(wl.x, wl.y, wl.w, wl.h, corner);
      ctx.clip();
      const cropZoom = Math.max(1, Math.min(2.5, wc.crop_zoom ?? 1));
      const cropX = Math.max(-0.5, Math.min(0.5, wc.crop_x ?? 0));
      const cropY = Math.max(-0.5, Math.min(0.5, wc.crop_y ?? 0));
      const cx = wl.x + wl.w / 2;
      const cy = wl.y + wl.h / 2;
      ctx.translate(cx + cropX * wl.w * (cropZoom - 1), cy + cropY * wl.h * (cropZoom - 1));
      ctx.scale(cropZoom, cropZoom);
      ctx.translate(-cx, -cy);
      const camSrc = cameraSource(media.webcam, packed);
      if (camSrc) {
        const [rx, ry, rw, rh] = camSrc.region;
        const boxAspect = wl.w / Math.max(1, wl.h);
        const vidAspect = rw / Math.max(1, rh);
        let sw = rw;
        let sh = rh;
        if (vidAspect > boxAspect) sw = rh * boxAspect;
        else sh = rw / boxAspect;
        const sx = rx + (rw - sw) / 2;
        const sy = ry + (rh - sh) / 2;
        if (wc.mirror) {
          ctx.translate(wl.x + wl.w, wl.y);
          ctx.scale(-1, 1);
          ctx.drawImage(camSrc.el, sx, sy, sw, sh, 0, 0, wl.w, wl.h);
        } else {
          ctx.drawImage(camSrc.el, sx, sy, sw, sh, wl.x, wl.y, wl.w, wl.h);
        }
      } else {
        drawCameraPlaceholder(ctx, wl.x, wl.y, Math.max(wl.w, wl.h));
      }
      ctx.restore();

      const bgBlur = Math.max(0, Math.min(1, wc.bg_blur ?? 0));
      if (bgBlur > 0.01) blurWebcamEdge(canvas, ctx, wl, corner, k, bgBlur);

      if (wc.border) {
        ctx.save();
        ctx.globalAlpha = alpha * wl.opacity;
        ctx.beginPath();
        ctx.roundRect(wl.x + 0.75, wl.y + 0.75, wl.w - 1.5, wl.h - 1.5, Math.max(0, corner - 0.75));
        ctx.strokeStyle = "rgba(255,255,255,0.22)";
        ctx.lineWidth = 1.5;
        ctx.stroke();
        ctx.restore();
      }
    }
  }

  if (tr.dipBlack > 0.001) {
    ctx.save();
    ctx.globalAlpha = Math.max(0, Math.min(1, tr.dipBlack));
    ctx.fillStyle = "#000000";
    ctx.fillRect(0, 0, outW, outH);
    ctx.restore();
  }

  const safe = geo.safeActive ? geo.safe : null;
  const mark = options.watermark ? markRect(outW, outH, geo.safe, project.webcam) : null;
  let hudBottomPad = 0;
  if (project.show_keystrokes && cam.activeKeystroke && cam.keystrokeAlpha > 0.005) {
    const unit = H / 1080;
    const fs = Math.round(22 * unit);
    ctx.save();
    ctx.globalAlpha = alpha * cam.keystrokeAlpha;
    ctx.font = `600 ${fs}px "Geist Variable", "Geist", ui-sans-serif, system-ui, sans-serif`;
    const tw = ctx.measureText(cam.activeKeystroke).width + fs * 1.6;
    const th = fs * 2;
    const { x: kx, y: ky } = placeInSafe(
      fx + (W - tw) / 2,
      fy + H - th - 36 * unit,
      tw,
      th,
      safe,
      0,
      unit,
    );
    hudBottomPad = th + 10 * unit;
    ctx.fillStyle = "rgba(12,12,14,0.88)";
    ctx.beginPath();
    ctx.roundRect(kx, ky, tw, th, th / 2);
    ctx.fill();
    ctx.strokeStyle = "rgba(255,255,255,0.16)";
    ctx.lineWidth = Math.max(1, unit);
    ctx.stroke();
    ctx.fillStyle = "#FAFAFA";
    ctx.textAlign = "center";
    ctx.textBaseline = "middle";
    ctx.fillText(cam.activeKeystroke, kx + tw / 2, ky + th / 2 + 1);
    ctx.restore();
  }

  if (project.show_captions) {
    const cap = activeCaptionAt(tMs, project.captions);
    if (cap && cap.alpha > 0.005) {
      const style = project.caption_style ?? DEFAULT_CAPTION_STYLE;
      const fontScale = Math.max(0.75, Math.min(1.5, style.font_scale ?? 1));
      const unit = H / 1080;
      const canvasUnit = Math.max(Math.min(outW, outH) / 1080, unit);
      const fs = Math.max(12, Math.round(30 * canvasUnit * fontScale));
      const preset = style.preset ?? "pill";
      const isBold = preset === "bold";
      const isOutline = preset === "outline" || isBold;
      const isMinimal = preset === "minimal";
      const isKaraoke = preset === "karaoke";
      ctx.save();
      ctx.globalAlpha = alpha * cap.alpha;
      ctx.font = `650 ${fs}px "Geist Variable", "Geist", ui-sans-serif, system-ui, sans-serif`;
      const words = cap.cue.words?.length
        ? cap.cue.words.map((w) => w.word)
        : cap.cue.text.split(/\s+/).filter(Boolean);
      const padX = fs * 1.1;
      const maxBoxW = Math.max(64, Math.min(outW, safe?.w ?? outW, Math.round(W * 0.88)));
      const limit = Math.max(fs, maxBoxW - padX * 2);
      const lines = layCaptionLines(ctx, words, limit);
      const maxLineW = lines.reduce((acc, line) => Math.max(acc, line.width), 0);
      const lineStep = fs * 1.28;
      const padY = fs * (isMinimal ? 0.42 : 0.56);
      const boxW = Math.min(maxBoxW, Math.ceil(maxLineW + padX * 2));
      const boxH = Math.ceil(Math.max(1, lines.length) * lineStep + padY * 2);
      const placed = placeInSafe(
        fx + (W - boxW) / 2,
        style.position === "top"
          ? fy + 36 * unit
          : style.position === "center"
            ? fy + (H - boxH) / 2
            : fy + H - boxH - 40 * unit - hudBottomPad,
        boxW,
        boxH,
        safe,
        hudBottomPad,
        unit,
      );
      const bx = placed.x;
      const by = liftClearOf({ x: placed.x, y: placed.y, w: boxW, h: boxH }, mark, 12 * unit).y;
      if (!isOutline) {
        ctx.fillStyle = isMinimal
          ? "rgba(10,11,15,0.68)"
          : isKaraoke
            ? "rgba(8,8,12,0.90)"
            : "rgba(10,11,15,0.86)";
        ctx.beginPath();
        ctx.roundRect(bx, by, boxW, boxH, Math.min(fs * (isMinimal ? 0.36 : 0.62), boxH / 2));
        ctx.fill();
        ctx.strokeStyle = isMinimal
          ? "rgba(255,255,255,0.10)"
          : isKaraoke
            ? "rgba(255,255,255,0.18)"
            : "rgba(255,255,255,0.16)";
        ctx.lineWidth = Math.max(1, unit);
        ctx.stroke();
      }
      ctx.textAlign = "left";
      ctx.textBaseline = "middle";
      const firstLineCy = by + padY + lineStep / 2 + 1;
      lines.forEach((line, lineIdx) => {
        const left = bx + (boxW - line.width) / 2;
        const midY = firstLineCy + lineIdx * lineStep;
        for (const word of line.words) {
          const active = word.index === cap.activeWord;
          if (active && !isOutline) {
            if (isMinimal) {
              ctx.fillStyle = "rgba(255,255,255,0.92)";
              ctx.fillRect(
                left + word.x0,
                midY + fs * 0.52,
                word.x1 - word.x0,
                Math.max(2, fs * 0.1),
              );
            } else {
              ctx.fillStyle = isKaraoke ? "rgba(245,158,11,0.94)" : "rgba(10,132,255,0.92)";
              ctx.beginPath();
              ctx.roundRect(
                left + word.x0 - fs * 0.24,
                midY - fs * 0.62,
                word.x1 - word.x0 + fs * 0.48,
                fs * 1.24,
                fs * 0.3,
              );
              ctx.fill();
            }
          }
          if (isOutline) {
            ctx.lineWidth = Math.max(2, fs * (isBold ? 0.2 : 0.14));
            ctx.strokeStyle = isBold ? "rgba(0,0,0,0.94)" : "rgba(0,0,0,0.85)";
            ctx.lineJoin = "round";
            ctx.strokeText(word.text, left + word.x0, midY);
          }
          ctx.fillStyle = active
            ? isBold
              ? "#FACC15"
              : isKaraoke
                ? "#09090B"
                : isOutline
                  ? "#38BDF8"
                  : "#FFFFFF"
            : "#F4F6FA";
          ctx.fillText(word.text, left + word.x0, midY);
        }
      });
      ctx.restore();
    }
  }
  if (mark) drawWatermark(ctx, mark);
}

interface LaidCaptionWord {
  index: number;
  text: string;
  x0: number;
  x1: number;
}

interface LaidCaptionLine {
  words: LaidCaptionWord[];
  width: number;
}

function layCaptionLines(ctx: Ctx2D, words: readonly string[], limit: number): LaidCaptionLine[] {
  const spaceW = ctx.measureText(" ").width;
  const lines: LaidCaptionLine[] = [];
  let cur: LaidCaptionWord[] = [];
  let x = 0;
  for (let index = 0; index < words.length; index++) {
    const word = words[index] ?? "";
    const wWidth = ctx.measureText(word).width;
    const needed = cur.length > 0 ? x + spaceW + wWidth : wWidth;
    if (cur.length > 0 && needed > limit && lines.length === 0) {
      lines.push({ words: cur, width: x });
      cur = [];
      x = 0;
    }
    const start = cur.length > 0 ? x + spaceW : 0;
    let text = word;
    let end = start + wWidth;
    if (end > limit && cur.length > 0) {
      const chars = [...word];
      text = "";
      end = start;
      for (const ch of chars) {
        const next = start + ctx.measureText(text + ch).width;
        if (next > limit) break;
        text += ch;
        end = next;
      }
    }
    if (text) cur.push({ index, text, x0: start, x1: end });
    x = end;
    if (x >= limit && lines.length > 0) break;
  }
  if (cur.length > 0) lines.push({ words: cur, width: x });
  return lines;
}
