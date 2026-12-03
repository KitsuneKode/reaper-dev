import type { VideoMask, VideoMaskKind, VideoMaskStyle } from "../../lib/types";
import { peakIn } from "./timeline";

export const MIN_MASK_SIZE = 0.04;
export const DEFAULT_MASK_DURATION_MS = 3000;
export const MIN_MASK_DURATION_MS = 250;

export interface MaskRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export type MaskCorner = "nw" | "ne" | "sw" | "se";

const clamp = (value: number, min: number, max: number): number =>
  Math.max(min, Math.min(max, value));

const finiteOr = (value: number, fallback: number): number =>
  Number.isFinite(value) ? value : fallback;

function generateMaskId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `mask-${crypto.randomUUID().slice(0, 8)}`;
  }
  return `mask-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`;
}

export function computeViewportWindow(
  scrollLeft: number,
  clientWidth: number,
  contentWidth: number,
): { leftPct: number; widthPct: number } {
  const cw = finiteOr(clientWidth, 0);
  const tw = finiteOr(contentWidth, 0);
  if (tw <= 0 || cw <= 0 || cw >= tw) {
    return { leftPct: 0, widthPct: 100 };
  }
  const widthPct = clamp((cw / tw) * 100, 0, 100);
  const maxScroll = Math.max(0, tw - cw);
  const sl = clamp(finiteOr(scrollLeft, 0), 0, maxScroll);
  const leftPct = clamp((sl / tw) * 100, 0, 100 - widthPct);
  return { leftPct, widthPct };
}

export function scrollLeftFromOverviewClick(
  clickRatio: number,
  clientWidth: number,
  contentWidth: number,
): number {
  const cw = finiteOr(clientWidth, 0);
  const tw = finiteOr(contentWidth, 0);
  const maxScroll = Math.max(0, tw - cw);
  if (maxScroll <= 0 || cw <= 0) return 0;
  const ratio = clamp(finiteOr(clickRatio, 0), 0, 1);
  const targetLeft = ratio * tw - cw / 2;
  return clamp(targetLeft, 0, maxScroll);
}

export function editLoopRange(
  centerMs: number,
  durationMs: number,
  radiusMs = 1500,
): [number, number] {
  const dur = Math.max(0, Math.round(finiteOr(durationMs, 0)));
  if (dur <= 0) return [0, 0];
  const r = Math.max(0, Math.round(finiteOr(radiusMs, 1500)));
  const center = clamp(Math.round(finiteOr(centerMs, 0)), 0, dur);
  return [Math.max(0, center - r), Math.min(dur, center + r)];
}

export function clampMaskRect(mask: Pick<VideoMask, "x" | "y" | "w" | "h">): MaskRect {
  const w = clamp(finiteOr(mask.w, MIN_MASK_SIZE), MIN_MASK_SIZE, 1);
  const h = clamp(finiteOr(mask.h, MIN_MASK_SIZE), MIN_MASK_SIZE, 1);
  const x = clamp(finiteOr(mask.x, 0), 0, 1 - w);
  const y = clamp(finiteOr(mask.y, 0), 0, 1 - h);
  return { x, y, w, h };
}

export function defaultMaskAt(
  playheadMs: number,
  durationMs: number,
  kind: VideoMaskKind = "mask",
): VideoMask {
  const dur = Math.max(0, Math.round(finiteOr(durationMs, 0)));
  let start = clamp(Math.round(finiteOr(playheadMs, 0)), 0, dur);
  if (dur > 0 && start >= dur) {
    start = Math.max(0, dur - Math.min(DEFAULT_MASK_DURATION_MS, dur));
  }
  const end = Math.min(dur, start + DEFAULT_MASK_DURATION_MS);
  const rect =
    kind === "highlight"
      ? { x: 0.3, y: 0.3, w: 0.4, h: 0.4 }
      : { x: 0.34, y: 0.38, w: 0.32, h: 0.24 };

  return {
    id: generateMaskId(),
    start_ms: start,
    end_ms: end,
    ...rect,
    kind,
    style: "blur",
    opacity: kind === "highlight" ? 0.65 : 1,
  };
}

export function activeMasksAt(
  masks: readonly VideoMask[] | undefined,
  sourceMs: number,
): VideoMask[] {
  if (!masks || masks.length === 0 || !Number.isFinite(sourceMs)) return [];
  return masks.filter(
    (mask) => mask.end_ms >= mask.start_ms && sourceMs >= mask.start_ms && sourceMs <= mask.end_ms,
  );
}

const MASK_STYLE_ORDER: readonly VideoMaskStyle[] = ["blur", "pixelate", "solid"];

export function nextMaskStyle(style: VideoMaskStyle): VideoMaskStyle {
  const idx = MASK_STYLE_ORDER.indexOf(style);
  return MASK_STYLE_ORDER[(idx + 1) % MASK_STYLE_ORDER.length] ?? "blur";
}

export function moveMaskRect(
  orig: Pick<VideoMask, "x" | "y" | "w" | "h">,
  dx: number,
  dy: number,
): MaskRect {
  const base = clampMaskRect(orig);
  return clampMaskRect({
    x: base.x + finiteOr(dx, 0),
    y: base.y + finiteOr(dy, 0),
    w: base.w,
    h: base.h,
  });
}

export function resizeMaskRect(
  orig: Pick<VideoMask, "x" | "y" | "w" | "h">,
  corner: MaskCorner,
  dx: number,
  dy: number,
): MaskRect {
  const base = clampMaskRect(orig);
  const deltaX = finiteOr(dx, 0);
  const deltaY = finiteOr(dy, 0);
  const right = base.x + base.w;
  const bottom = base.y + base.h;

  const isWest = corner === "nw" || corner === "sw";
  const isNorth = corner === "nw" || corner === "ne";

  const nextLeft = isWest ? clamp(base.x + deltaX, 0, right - MIN_MASK_SIZE) : base.x;
  const nextRight = isWest ? right : clamp(right + deltaX, base.x + MIN_MASK_SIZE, 1);
  const nextTop = isNorth ? clamp(base.y + deltaY, 0, bottom - MIN_MASK_SIZE) : base.y;
  const nextBottom = isNorth ? bottom : clamp(bottom + deltaY, base.y + MIN_MASK_SIZE, 1);

  return clampMaskRect({
    x: nextLeft,
    y: nextTop,
    w: nextRight - nextLeft,
    h: nextBottom - nextTop,
  });
}

export function nudgeMaskTiming(
  mask: Pick<VideoMask, "start_ms" | "end_ms">,
  field: "start_ms" | "end_ms",
  deltaMs: number,
  durationMs: number,
  minDurMs = MIN_MASK_DURATION_MS,
): { start_ms: number; end_ms: number } {
  const dur = Math.max(0, Math.round(finiteOr(durationMs, 0)));
  const minSpan = Math.min(dur, Math.max(0, Math.round(minDurMs)));
  const curStart = clamp(Math.round(mask.start_ms), 0, dur);
  const curEnd = clamp(Math.round(mask.end_ms), curStart, dur);
  const step = Math.round(finiteOr(deltaMs, 0));

  if (field === "start_ms") {
    const nextStart = clamp(curStart + step, 0, Math.max(0, curEnd - minSpan));
    return { start_ms: nextStart, end_ms: curEnd };
  }
  const nextEnd = clamp(curEnd + step, Math.min(dur, curStart + minSpan), dur);
  return { start_ms: curStart, end_ms: nextEnd };
}

export function buildOverviewWavePath(
  peaks: number[] | null,
  barCount = 96,
  width = 960,
  height = 20,
): string | null {
  if (!peaks || peaks.length === 0 || barCount <= 0) return null;
  const count = Math.max(1, Math.round(barCount));
  const slotW = width / count;
  const barW = Math.max(1, slotW * 0.62);
  const padX = (slotW - barW) / 2;
  let d = "";
  for (let i = 0; i < count; i++) {
    const amp = clamp(peakIn(peaks, i / count, (i + 1) / count), 0, 1);
    const barH = Math.max(1.5, amp * height);
    const x = (i * slotW + padX).toFixed(2);
    const y = (height - barH).toFixed(2);
    d += `M${x} ${y}h${barW.toFixed(2)}v${barH.toFixed(2)}h-${barW.toFixed(2)}z`;
  }
  return d;
}
