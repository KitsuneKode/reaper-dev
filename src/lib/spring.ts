import type {
  CaptionCue,
  CursorSample,
  CursorStyle,
  EasingStyle,
  KeystrokeEvent,
  VideoTrimRange,
  WebcamConfig,
  ZoomKeyframe,
} from "./types";

export interface CameraState {
  scale: number;
  centerX: number;
  centerY: number;
  cursorX: number;
  cursorY: number;
  cursorClickScale: number;
  cursorOpacity: number;
  rippleProgress: number | null;
  activeKeystroke: string | null;
  keystrokeAlpha: number;
}

const OMEGA: Record<EasingStyle, number> = {
  quick: 11,
  smooth: 8,
  mellow: 5.5,
};

export function springProgress(t: number, style: EasingStyle = "smooth"): number {
  const x = Math.max(0, Math.min(1, t));
  const w = OMEGA[style] ?? OMEGA.smooth;
  const raw = 1 - (1 + w * x) * Math.exp(-w * x);
  const end = 1 - (1 + w) * Math.exp(-w);
  return Math.min(1, raw / end);
}

export function logLerp(a: number, b: number, t: number): number {
  const sa = Math.max(1e-6, a);
  const sb = Math.max(1e-6, b);
  return Math.exp(Math.log(sa) + (Math.log(sb) - Math.log(sa)) * t);
}

export const ZOOM_MIN_SCALE = 1;
export const ZOOM_MAX_SCALE = 4;
const ZOOM_RAMP_MAX_MS = 520;
const ZOOM_RAMP_FRACTION = 0.32;
const ZOOM_MIN_DURATION_MS = 200;
const ZOOM_PAN_GAP_MS = 600;

const clamp01 = (v: number) => Math.max(0, Math.min(1, v));

function zoomRampMs(z: ZoomKeyframe): number {
  const dur = Math.max(ZOOM_MIN_DURATION_MS, z.end_ms - z.start_ms);
  return Math.min(ZOOM_RAMP_MAX_MS, dur * ZOOM_RAMP_FRACTION);
}

export function zoomWeightAt(tMs: number, z: ZoomKeyframe): number {
  if (tMs < z.start_ms || tMs > z.end_ms) return 0;
  if (z.instant) return 1;
  const ramp = zoomRampMs(z);
  if (tMs < z.start_ms + ramp) return springProgress((tMs - z.start_ms) / ramp, z.easing);
  if (tMs > z.end_ms - ramp) return springProgress((z.end_ms - tMs) / ramp, z.easing);
  return 1;
}

export function evaluateSmoothZoomAt(
  tMs: number,
  zooms: ZoomKeyframe[],
): { scale: number; cx: number; cy: number; followCursor: boolean } {
  const sorted = zooms.length > 1 ? zooms.toSorted((a, b) => a.start_ms - b.start_ms) : zooms;
  for (let i = 0; i + 1 < sorted.length; i++) {
    const a = sorted[i];
    const b = sorted[i + 1];
    if (!a || !b || b.start_ms < a.end_ms) continue;
    if (b.start_ms - a.end_ms <= ZOOM_PAN_GAP_MS) {
      const bridgeStart = Math.max(a.start_ms, a.end_ms - zoomRampMs(a));
      const bridgeEnd = Math.min(b.end_ms, b.start_ms + zoomRampMs(b));
      if (bridgeEnd > bridgeStart && tMs >= bridgeStart && tMs <= bridgeEnd) {
        const u = clamp01((tMs - bridgeStart) / (bridgeEnd - bridgeStart));
        const p = springProgress(u, b.easing);
        const sa = Math.min(ZOOM_MAX_SCALE, Math.max(ZOOM_MIN_SCALE, a.scale));
        const sb = Math.min(ZOOM_MAX_SCALE, Math.max(ZOOM_MIN_SCALE, b.scale));
        const ax = clamp01(a.target_x);
        const ay = clamp01(a.target_y);
        return {
          scale: logLerp(sa, sb, p),
          cx: ax + (clamp01(b.target_x) - ax) * p,
          cy: ay + (clamp01(b.target_y) - ay) * p,
          followCursor: p < 0.5 ? a.follow_cursor !== false : b.follow_cursor !== false,
        };
      }
    }
  }
  let best: ZoomKeyframe | null = null;
  let bestWeight = 0;
  let bestScale = 1;
  for (const z of sorted) {
    const w = zoomWeightAt(tMs, z);
    if (w <= 0) continue;
    const s = logLerp(1, Math.min(ZOOM_MAX_SCALE, Math.max(ZOOM_MIN_SCALE, z.scale)), w);
    if (s > bestScale) {
      bestScale = s;
      bestWeight = w;
      best = z;
    }
  }
  if (!best) return { scale: 1, cx: 0.5, cy: 0.5, followCursor: false };
  return {
    scale: bestScale,
    cx: 0.5 + (clamp01(best.target_x) - 0.5) * bestWeight,
    cy: 0.5 + (clamp01(best.target_y) - 0.5) * bestWeight,
    followCursor: best.follow_cursor !== false,
  };
}

export function evaluateZoomAt(
  tMs: number,
  zooms: ZoomKeyframe[],
): { scale: number; cx: number; cy: number } {
  let best: ZoomKeyframe | null = null;
  let bestWeight = 0;
  let bestScale = 1;
  for (const z of zooms) {
    const w = zoomWeightAt(tMs, z);
    if (w <= 0) continue;
    const s = logLerp(1, Math.min(ZOOM_MAX_SCALE, Math.max(ZOOM_MIN_SCALE, z.scale)), w);
    if (s > bestScale) {
      bestScale = s;
      bestWeight = w;
      best = z;
    }
  }
  if (!best) return { scale: 1, cx: 0.5, cy: 0.5 };
  return {
    scale: bestScale,
    cx: 0.5 + (clamp01(best.target_x) - 0.5) * bestWeight,
    cy: 0.5 + (clamp01(best.target_y) - 0.5) * bestWeight,
  };
}

const CLICK_LEAD_MS = 130;
const CLICK_TAIL_MS = 260;
const CLICK_DIP = 0.2;
const IDLE_HOLD_MS = 2500;
const IDLE_FADE_MS = 450;
const IDLE_MOVE_EPS = 0.003;

export function lowerBound(sorted: readonly number[], value: number): number {
  let lo = 0;
  let hi = sorted.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((sorted[mid] ?? Infinity) < value) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export function upperBound(sorted: readonly number[], value: number): number {
  let lo = 0;
  let hi = sorted.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((sorted[mid] ?? Infinity) <= value) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

export interface CursorTrack {
  clicksMs: number[];
  activeMs: number[];
}

const cursorTracks = new WeakMap<readonly CursorSample[], CursorTrack>();

export function isRealClick(s: Pick<CursorSample, "clicked" | "button">): boolean {
  return s.clicked && s.button !== "dwell";
}

export function cursorTrackOf(samples: readonly CursorSample[]): CursorTrack {
  const cached = cursorTracks.get(samples);
  if (cached) return cached;
  const sorted = samples.toSorted((a, b) => a.t_ms - b.t_ms);
  const clicksMs: number[] = [];
  const activeMs: number[] = [];
  let prevX: number | null = null;
  let prevY: number | null = null;
  for (const s of sorted) {
    const clicked = isRealClick(s);
    if (clicked) clicksMs.push(s.t_ms);
    const moved =
      prevX === null || prevY === null || Math.hypot(s.x - prevX, s.y - prevY) > IDLE_MOVE_EPS;
    if (moved || clicked) {
      activeMs.push(s.t_ms);
      prevX = s.x;
      prevY = s.y;
    }
  }
  const track = { clicksMs, activeMs };
  cursorTracks.set(samples, track);
  return track;
}

function clickDip(dt: number): number {
  return dt < 0
    ? 1 - clamp01(1 + dt / CLICK_LEAD_MS) * CLICK_DIP
    : 1 - CLICK_DIP + clamp01(dt / CLICK_TAIL_MS) * CLICK_DIP;
}

export function cursorClickScaleAndOpacity(
  tMs: number,
  samples: readonly CursorSample[],
): { clickScale: number; opacity: number } {
  if (samples.length === 0) return { clickScale: 1, opacity: 1 };
  const { clicksMs, activeMs } = cursorTrackOf(samples);
  let clickScale = 1;
  for (let i = lowerBound(clicksMs, tMs - CLICK_TAIL_MS); i < clicksMs.length; i++) {
    const dt = tMs - (clicksMs[i] ?? 0);
    if (dt < -CLICK_LEAD_MS) break;
    if (dt <= CLICK_TAIL_MS) clickScale = Math.min(clickScale, clickDip(dt));
  }
  const seen = upperBound(activeMs, tMs);
  const lastActiveMs = seen > 0 ? (activeMs[seen - 1] ?? 0) : 0;
  const idleMs = Math.max(0, tMs - lastActiveMs);
  const opacity = idleMs <= IDLE_HOLD_MS ? 1 : clamp01(1 - (idleMs - IDLE_HOLD_MS) / IDLE_FADE_MS);
  return { clickScale, opacity };
}

export function editSegments(trim: VideoTrimRange): [number, number][] {
  const cuts = trim.cuts
    .filter(([a, b]) => b > a)
    .map(([a, b]) => [a, b] as [number, number])
    .toSorted((x, y) => x[0] - y[0] || x[1] - y[1]);
  const merged: [number, number][] = [];
  for (const [a, b] of cuts) {
    const last = merged[merged.length - 1];
    if (last && a <= last[1]) last[1] = Math.max(last[1], b);
    else merged.push([a, b]);
  }
  const segments: [number, number][] = [];
  let cursor = trim.start_ms;
  for (const [ca, cb] of merged) {
    if (cb <= trim.start_ms || ca >= trim.end_ms) continue;
    const a = Math.max(ca, trim.start_ms);
    const b = Math.min(cb, trim.end_ms);
    if (a > cursor) segments.push([cursor, a]);
    cursor = Math.max(cursor, b);
  }
  if (cursor < trim.end_ms) segments.push([cursor, trim.end_ms]);
  return segments;
}

/** Kept source time (cuts removed, before speed) at a source time; divide by speed for the studio mix clock. */
export function sourceToMixMs(tMs: number, segments: [number, number][]): number {
  let kept = 0;
  for (const [a, b] of segments) {
    if (tMs < a) return kept;
    if (tMs < b) return kept + (tMs - a);
    kept += b - a;
  }
  return kept;
}

export function computeWebcamBubbleScale(zoomScale: number, autoShrink: boolean): number {
  if (!autoShrink || zoomScale <= 1.02) return 1;
  const zoomIntensity = Math.min(1, (zoomScale - 1) / 0.85);
  return 1 - zoomIntensity * 0.32;
}

export interface BubbleRect {
  x: number;
  y: number;
  size: number;
}

export function anchoredBubbleRect(
  outW: number,
  outH: number,
  wc: Pick<WebcamConfig, "x" | "y" | "size">,
  shrink: number,
  margin = 8,
): BubbleRect {
  const full = Math.round(outH * Math.max(0.1, Math.min(0.6, wc.size)));
  const fx = Math.max(margin, Math.min(outW - full - margin, wc.x * outW - full / 2));
  const fy = Math.max(margin, Math.min(outH - full - margin, wc.y * outH - full / 2));
  const size = full * Math.max(0.2, Math.min(1, shrink));
  const anchorRight = fx + full / 2 > outW / 2;
  const anchorBottom = fy + full / 2 > outH / 2;
  return {
    x: anchorRight ? fx + full - size : fx,
    y: anchorBottom ? fy + full - size : fy,
    size,
  };
}

export function skipCutAt(tMs: number, cuts: [number, number][]): number {
  for (const [start, end] of cuts) {
    if (tMs >= start && tMs < end) {
      return end;
    }
  }
  return tMs;
}

export function chapterTitleAt(
  tMs: number,
  chapters: { t_ms: number; title: string }[] | undefined,
  zooms: ZoomKeyframe[],
): string | null {
  if (chapters && chapters.length > 0) {
    let active: string | null = chapters[0]?.title ?? null;
    for (const ch of chapters) {
      if (ch.t_ms <= tMs) active = ch.title;
      else break;
    }
    return active;
  }
  const z = zooms.find((item) => tMs >= item.start_ms && tMs <= item.end_ms);
  return z ? `Zoom ${z.scale.toFixed(1)}×` : null;
}

export interface TransitionFx {
  sceneAlpha: number;
  zoomBoost: number;
  dipBlack: number;
}

function smoothstep01(t: number): number {
  const x = Math.max(0, Math.min(1, t));
  return x * x * (3 - 2 * x);
}

export function evaluateTransitionAt(
  tMs: number,
  trim: VideoTrimRange,
  transition: string | undefined,
): TransitionFx {
  const segs = editSegments(trim);
  if (segs.length === 0 || !transition || transition === "cut") {
    return { sceneAlpha: 1, zoomBoost: 1, dipBlack: 0 };
  }
  const firstStart = segs[0]?.[0] ?? trim.start_ms;
  const lastEnd = segs[segs.length - 1]?.[1] ?? trim.end_ms;
  const totalSpan = Math.max(0, lastEnd - firstStart);
  const outerFade =
    transition === "fade" || transition === "dissolve"
      ? Math.min(360, totalSpan * 0.18)
      : transition === "zoom-punch"
        ? Math.min(160, totalSpan * 0.12)
        : 0;
  let sceneAlpha =
    outerFade > 10
      ? Math.max(0, Math.min(1, Math.min(tMs - firstStart, lastEnd - tMs) / outerFade))
      : 1;
  let zoomBoost = 1;
  let dipBlack = 0;

  if (segs.length > 1) {
    const halfWindow =
      transition === "fade"
        ? 160
        : transition === "dissolve"
          ? 200
          : transition === "zoom-punch"
            ? 180
            : 0;
    if (halfWindow > 0) {
      let bestStrength = 0;
      for (let i = 0; i + 1 < segs.length; i++) {
        const left = segs[i];
        const right = segs[i + 1];
        if (!left || !right) continue;
        const wLeft = Math.min(halfWindow, Math.max(0, left[1] - left[0]) * 0.35);
        const wRight = Math.min(halfWindow, Math.max(0, right[1] - right[0]) * 0.35);
        if (tMs >= left[0] && tMs <= left[1] && wLeft > 1) {
          const dist = Math.max(0, left[1] - tMs);
          if (dist < wLeft) bestStrength = Math.max(bestStrength, smoothstep01(1 - dist / wLeft));
        }
        if (tMs >= right[0] && tMs <= right[1] && wRight > 1) {
          const dist = Math.max(0, tMs - right[0]);
          if (dist < wRight) bestStrength = Math.max(bestStrength, smoothstep01(1 - dist / wRight));
        }
      }
      if (bestStrength > 0) {
        if (transition === "fade") dipBlack = bestStrength * 0.96;
        else if (transition === "dissolve") sceneAlpha *= 1 - bestStrength * 0.78;
        else if (transition === "zoom-punch") zoomBoost = 1 + bestStrength * 0.14;
      }
    }
  }
  return { sceneAlpha, zoomBoost, dipBlack };
}

export function transitionOpacityAt(
  tMs: number,
  startMs: number,
  endMs: number,
  transition: string | undefined,
): number {
  if (transition !== "fade" && transition !== "dissolve") return 1;
  const fadeMs = Math.min(360, (endMs - startMs) * 0.18);
  if (fadeMs <= 10) return 1;
  if (tMs < startMs + fadeMs) {
    return Math.max(0, Math.min(1, (tMs - startMs) / fadeMs));
  }
  if (tMs > endMs - fadeMs) {
    return Math.max(0, Math.min(1, (endMs - tMs) / fadeMs));
  }
  return 1;
}

export function gradientVector(
  w: number,
  h: number,
  angleDeg: number,
): [number, number, number, number] {
  const rad = ((angleDeg - 90) * Math.PI) / 180;
  const dx = Math.cos(rad);
  const dy = Math.sin(rad);
  const cx = w * 0.5;
  const cy = h * 0.5;
  const half = Math.abs(dx * w) * 0.5 + Math.abs(dy * h) * 0.5;
  return [cx - dx * half, cy - dy * half, cx + dx * half, cy + dy * half];
}

function hermite(
  p0: number,
  p1: number,
  p2: number,
  p3: number,
  t0: number,
  t1: number,
  t2: number,
  t3: number,
  f: number,
): number {
  const span = t2 - t1;
  const m1 = t2 > t0 ? ((p2 - p0) / (t2 - t0)) * span : p2 - p1;
  const m2 = t3 > t1 ? ((p3 - p1) / (t3 - t1)) * span : p2 - p1;
  const f2 = f * f;
  const f3 = f2 * f;
  return (
    (2 * f3 - 3 * f2 + 1) * p1 + (f3 - 2 * f2 + f) * m1 + (-2 * f3 + 3 * f2) * p2 + (f3 - f2) * m2
  );
}

function sameCursorMonitor(a: CursorSample, b: CursorSample): boolean {
  return !a.monitor || !b.monitor || a.monitor === b.monitor;
}

export function sampleCursorAt(
  tMs: number,
  samples: CursorSample[],
  smooth: boolean,
): { x: number; y: number; ripple: number | null } {
  const n = samples.length;
  if (!n) return { x: 0.5, y: 0.5, ripple: null };

  let lo = 0;
  let hi = n - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if ((samples[mid]?.t_ms ?? Infinity) <= tMs) lo = mid;
    else hi = mid - 1;
  }
  const idx = lo;
  const cur = samples[idx];
  const next = samples[Math.min(n - 1, idx + 1)];
  if (!cur || !next) return { x: 0.5, y: 0.5, ripple: null };
  let x = cur.x;
  let y = cur.y;
  if (next.t_ms > cur.t_ms && tMs > cur.t_ms && sameCursorMonitor(cur, next)) {
    const f = Math.max(0, Math.min(1, (tMs - cur.t_ms) / (next.t_ms - cur.t_ms)));
    if (smooth) {
      const prevCand = samples[Math.max(0, idx - 1)] ?? cur;
      const prev = sameCursorMonitor(prevCand, cur) ? prevCand : cur;
      const afterCand = samples[Math.min(n - 1, idx + 2)] ?? next;
      const after = sameCursorMonitor(afterCand, next) ? afterCand : next;
      x = hermite(prev.x, cur.x, next.x, after.x, prev.t_ms, cur.t_ms, next.t_ms, after.t_ms, f);
      y = hermite(prev.y, cur.y, next.y, after.y, prev.t_ms, cur.t_ms, next.t_ms, after.t_ms, f);
      x = Math.max(0, Math.min(1, x));
      y = Math.max(0, Math.min(1, y));
    } else {
      x = cur.x + (next.x - cur.x) * f;
      y = cur.y + (next.y - cur.y) * f;
    }
  }

  let ripple: number | null = null;
  for (let i = idx; i >= 0; i--) {
    const s = samples[i];
    if (!s) continue;
    const dt = tMs - s.t_ms;
    if (dt > 550) break;
    if (isRealClick(s) && dt >= 0) {
      ripple = dt / 550;
      break;
    }
  }
  return { x, y, ripple };
}

const KEYSTROKE_HOLD_MS = 1400;

interface KeystrokeTrack {
  sorted: KeystrokeEvent[];
  times: number[];
}

const keystrokeTracks = new WeakMap<readonly KeystrokeEvent[], KeystrokeTrack>();

function keystrokeTrackOf(keystrokes: readonly KeystrokeEvent[]): KeystrokeTrack {
  const cached = keystrokeTracks.get(keystrokes);
  if (cached) return cached;
  const sorted = keystrokes.toSorted((a, b) => a.t_ms - b.t_ms);
  const track = { sorted, times: sorted.map((k) => k.t_ms) };
  keystrokeTracks.set(keystrokes, track);
  return track;
}

export function keystrokeAt(
  tMs: number,
  keystrokes: readonly KeystrokeEvent[],
): KeystrokeEvent | null {
  if (keystrokes.length === 0) return null;
  const { sorted, times } = keystrokeTrackOf(keystrokes);
  const ks = sorted[upperBound(times, tMs) - 1];
  return ks && tMs - ks.t_ms <= KEYSTROKE_HOLD_MS ? ks : null;
}

export function followZoomCenter(
  cx: number,
  cy: number,
  scale: number,
  cursorX: number,
  cursorY: number,
  hasSamples: boolean,
): { cx: number; cy: number } {
  if (!hasSamples || scale <= 1.05) return { cx, cy };
  const blend = Math.min(1, (scale - 1.05) / 0.25);
  const deadzone = (0.5 / scale) * 0.6;
  const pull = (center: number, cur: number) => {
    const delta = cur - center;
    if (Math.abs(delta) <= deadzone) return center;
    const excess = delta - Math.sign(delta) * deadzone;
    return Math.max(0, Math.min(1, center + excess * 0.65 * blend));
  };
  return { cx: pull(cx, cursorX), cy: pull(cy, cursorY) };
}

export function evaluateCamera(
  tMs: number,
  zooms: ZoomKeyframe[],
  samples: CursorSample[],
  keystrokes: KeystrokeEvent[],
  smoothCursor: boolean,
): CameraState {
  const z = evaluateSmoothZoomAt(tMs, zooms);
  const c = sampleCursorAt(tMs, samples, smoothCursor);
  const followed = z.followCursor
    ? followZoomCenter(z.cx, z.cy, z.scale, c.x, c.y, samples.length > 0)
    : { cx: z.cx, cy: z.cy };
  let activeKeystroke: string | null = null;
  let keystrokeAlpha = 0;
  const ks = keystrokeAt(tMs, keystrokes);
  if (ks) {
    const dt = tMs - ks.t_ms;
    activeKeystroke = ks.label;
    if (dt < 140) keystrokeAlpha = dt / 140;
    else if (dt > 1160) keystrokeAlpha = Math.max(0, (KEYSTROKE_HOLD_MS - dt) / 240);
    else keystrokeAlpha = 1;
  }
  const { clickScale: cursorClickScale, opacity: cursorOpacity } = cursorClickScaleAndOpacity(
    tMs,
    samples,
  );

  return {
    scale: z.scale,
    centerX: followed.cx,
    centerY: followed.cy,
    cursorX: c.x,
    cursorY: c.y,
    cursorClickScale,
    cursorOpacity,
    rippleProgress: c.ripple,
    activeKeystroke,
    keystrokeAlpha,
  };
}

export type TimedSegment = [startMs: number, endMs: number, speed: number];

const timedCache = new WeakMap<VideoTrimRange, TimedSegment[]>();

function baseSpeed(trim: VideoTrimRange): number {
  return Math.max(0.25, Math.min(4, Number.isFinite(trim.speed) ? trim.speed : 1));
}

export function timedSegments(trim: VideoTrimRange): TimedSegment[] {
  const cached = timedCache.get(trim);
  if (cached) return cached;
  const speed = baseSpeed(trim);
  const ramps = (trim.speed_ramps ?? [])
    .filter((r) => r.end_ms > r.start_ms && Number.isFinite(r.speed))
    .map((r): TimedSegment => [r.start_ms, r.end_ms, Math.max(0.25, Math.min(8, r.speed))]);
  const out: TimedSegment[] = [];
  for (const [segA, segB] of editSegments(trim)) {
    if (ramps.length === 0) {
      out.push([segA, segB, speed]);
      continue;
    }
    const bounds = [segA, segB];
    for (const [ra, rb] of ramps) {
      if (ra > segA && ra < segB) bounds.push(ra);
      if (rb > segA && rb < segB) bounds.push(rb);
    }
    const sorted = [...new Set(bounds)].toSorted((x, y) => x - y);
    for (let i = 0; i + 1 < sorted.length; i++) {
      const a = sorted[i] ?? 0;
      const b = sorted[i + 1] ?? 0;
      if (b <= a) continue;
      const mid = a + Math.floor((b - a) / 2);
      const hit = ramps.findLast(([ra, rb]) => mid >= ra && mid < rb);
      const segSpeed = hit ? hit[2] : speed;
      const last = out[out.length - 1];
      if (last && last[1] === a && Math.abs(last[2] - segSpeed) < 1e-6) last[1] = b;
      else out.push([a, b, segSpeed]);
    }
  }
  timedCache.set(trim, out);
  return out;
}

export function speedAtSourceMs(tMs: number, trim: VideoTrimRange): number {
  for (const [a, b, s] of timedSegments(trim)) {
    if (tMs >= a && tMs < b) return s;
  }
  return baseSpeed(trim);
}

export function sourceToOutputMs(tMs: number, trim: VideoTrimRange): number {
  let out = 0;
  for (const [a, b, s] of timedSegments(trim)) {
    if (tMs < a) return out;
    if (tMs < b) return out + (tMs - a) / s;
    out += (b - a) / s;
  }
  return out;
}

export function outputDurationMs(trim: VideoTrimRange): number {
  return Math.round(timedSegments(trim).reduce((acc, [a, b, s]) => acc + (b - a) / s, 0));
}

const CURSOR_SHAPES: Record<string, CursorStyle> = {
  pointer: "pointer",
  hand: "pointer",
  grab: "pointer",
  ibeam: "ibeam",
  text: "ibeam",
  dot: "dot",
  ring: "dot",
  spotlight: "dot",
};

export function cursorStyleAt(
  tMs: number,
  samples: readonly CursorSample[],
  style: CursorStyle | undefined,
): CursorStyle {
  if (style && style !== "default") return style;
  if (samples.length === 0) return "default";
  let lo = 0;
  let hi = samples.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if ((samples[mid]?.t_ms ?? Infinity) <= tMs) lo = mid + 1;
    else hi = mid;
  }
  const shape = samples[Math.max(0, lo - 1)]?.shape?.trim().toLowerCase() ?? "";
  return Object.hasOwn(CURSOR_SHAPES, shape) ? (CURSOR_SHAPES[shape] ?? "default") : "default";
}

export interface WebcamLayout {
  x: number;
  y: number;
  w: number;
  h: number;
  radius: number;
  opacity: number;
}

export function webcamLayoutAt(
  outW: number,
  outH: number,
  wc: WebcamConfig,
  tMs: number,
  zoomScale: number,
): WebcamLayout {
  const shrink = computeWebcamBubbleScale(zoomScale, wc.auto_shrink_on_zoom);
  const r = anchoredBubbleRect(outW, outH, wc, shrink);
  const baseRadius =
    wc.shape === "circle" ? r.size / 2 : wc.shape === "squircle" ? r.size * 0.28 : r.size * 0.14;
  const kfs = wc.keyframes;
  if (!kfs || kfs.length === 0) {
    return { x: r.x, y: r.y, w: r.size, h: r.size, radius: baseRadius, opacity: 1 };
  }
  let bestMode: string | null = null;
  let bestW = 0;
  for (const kf of kfs) {
    if (tMs < kf.start_ms || tMs > kf.end_ms || kf.end_ms <= kf.start_ms) continue;
    const dur = Math.max(160, kf.end_ms - kf.start_ms);
    const ramp = Math.min(480, dur * 0.3);
    let w = 1;
    if (tMs < kf.start_ms + ramp) w = springProgress((tMs - kf.start_ms) / ramp, "smooth");
    else if (tMs > kf.end_ms - ramp) w = springProgress((kf.end_ms - tMs) / ramp, "smooth");
    if (w > bestW) {
      bestW = w;
      bestMode = kf.mode;
    }
  }
  if (!bestMode) {
    return { x: r.x, y: r.y, w: r.size, h: r.size, radius: baseRadius, opacity: 1 };
  }
  const lerp = (a: number, b: number) => a + (b - a) * bestW;
  const margin = Math.max(12, Math.min(36, Math.min(outW, outH) * 0.035));
  if (bestMode === "fullscreen") {
    return {
      x: lerp(r.x, margin),
      y: lerp(r.y, margin),
      w: lerp(r.size, Math.max(2, outW - margin * 2)),
      h: lerp(r.size, Math.max(2, outH - margin * 2)),
      radius: lerp(baseRadius, 20),
      opacity: 1,
    };
  }
  if (bestMode === "split") {
    const panelW = Math.max(2, outW * 0.38 - margin);
    return {
      x: lerp(r.x, outW - panelW - margin),
      y: lerp(r.y, margin),
      w: lerp(r.size, panelW),
      h: lerp(r.size, Math.max(2, outH - margin * 2)),
      radius: lerp(baseRadius, 18),
      opacity: 1,
    };
  }
  if (bestMode === "hidden") {
    return {
      x: r.x,
      y: r.y,
      w: r.size,
      h: r.size,
      radius: baseRadius,
      opacity: Math.max(0, Math.min(1, 1 - bestW)),
    };
  }
  return { x: r.x, y: r.y, w: r.size, h: r.size, radius: baseRadius, opacity: 1 };
}

export interface ActiveCaption {
  cue: CaptionCue;
  activeWord: number;
  alpha: number;
}

export function activeCaptionAt(
  tMs: number,
  captions: readonly CaptionCue[] | undefined,
): ActiveCaption | null {
  if (!captions || captions.length === 0) return null;
  const cue = captions.find(
    (c) => c.text.trim().length > 0 && tMs >= c.start_ms && tMs <= c.end_ms,
  );
  if (!cue) return null;
  const fadeIn = Math.max(0, Math.min(1, (tMs - cue.start_ms) / 90));
  const fadeOut = Math.max(0, Math.min(1, (cue.end_ms - tMs) / 90));
  const f = Math.min(fadeIn, fadeOut);
  const words = cue.words ?? [];
  const activeWord = words.findIndex((w) => tMs >= w.start_ms && tMs <= w.end_ms);
  return { cue, activeWord, alpha: f * f * (3 - 2 * f) };
}

export function formatTimecode(ms: number): string {
  const safe = Math.max(0, Math.round(ms));
  const totalSec = Math.floor(safe / 1000);
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  const tenths = Math.floor((safe % 1000) / 100);
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}.${tenths}`;
}

export function formatPillTimer(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `${mins}:${String(secs).padStart(2, "0")}`;
}

export function formatDuration(ms: number): string {
  const totalSec = Math.max(0, Math.round(ms / 1000));
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `${mins}:${String(secs).padStart(2, "0")}`;
}
