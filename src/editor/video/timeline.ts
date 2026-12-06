import { editSegments, speedAtSourceMs } from "../../lib/spring";
import type { MonitorTrack, VideoProject, VideoTrimRange, ZoomKeyframe } from "../../lib/types";
import type { OutputGeometry } from "../composite";
import { FILM_TRACK_H, SPEEDS, TL_ZOOM_MAX, TL_ZOOM_MIN, WAVE_H } from "./constants";

const TICK_STEPS = [250, 500, 1000, 2000, 5000, 10000, 15000, 30000, 60000, 120000, 300000];

export function tickStep(durationMs: number, widthPx: number): { minor: number; major: number } {
  const pxPerMs = widthPx / Math.max(1, durationMs);
  const minor = TICK_STEPS.find((s) => s * pxPerMs >= 9) ?? 300000;
  const major = TICK_STEPS.find((s) => s >= minor * 4 && s * pxPerMs >= 64) ?? minor * 5;
  return { minor, major };
}

export function rulerLabel(ms: number): string {
  const s = Math.round(ms / 1000);
  return `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
}

export function peakIn(peaks: number[], a: number, b: number): number {
  const ia = Math.max(0, Math.floor(a * peaks.length));
  const ib = Math.min(peaks.length, Math.max(ia + 1, Math.floor(b * peaks.length)));
  let m = 0;
  for (let j = ia; j < ib; j++) m = Math.max(m, peaks[j] ?? 0);
  return m;
}

export interface Ruler {
  minorD: string;
  majorD: string;
  labels: number[];
}

export function buildRuler(totalDur: number, trackWidth: number): Ruler {
  const { minor, major } = tickStep(totalDur, trackWidth);
  const pxPerMs = trackWidth / Math.max(1, totalDur);
  let minorD = "";
  let majorD = "";
  const labels: number[] = [];
  for (let t = 0; t <= totalDur + 1; t += minor) {
    const x = Math.round(t * pxPerMs) + 0.5;
    if (t % major === 0) {
      majorD += `M${x} 13V24`;
      if (t < totalDur - 400) labels.push(t);
    } else {
      minorD += `M${x} 18V24`;
    }
  }
  return { minorD, majorD, labels };
}

export function buildWave(
  peaks: number[] | null,
  trimWidthPx: number,
  trim: Pick<VideoTrimRange, "start_ms" | "end_ms">,
  totalDur: number,
): { d: string; w: number } | null {
  if (!peaks || peaks.length === 0) return null;
  const n = Math.max(8, Math.floor(trimWidthPx / 3));
  const a0 = trim.start_ms / totalDur;
  const span = (trim.end_ms - trim.start_ms) / totalDur;
  let d = "";
  for (let i = 0; i < n; i++) {
    const m = peakIn(peaks, a0 + (i / n) * span, a0 + ((i + 1) / n) * span);
    const h = Math.max(1.5, m * WAVE_H);
    d += `M${i * 3 + 0.6} ${(WAVE_H - h).toFixed(2)}h1.8v${h.toFixed(2)}h-1.8z`;
  }
  return { d, w: n * 3 };
}

export function clampAspect(width: number, height: number): number {
  return Math.max(0.25, Math.min(4, width / Math.max(1, height)));
}

export function filmTileWidth(width: number, height: number): number {
  return Math.max(24, Math.round(FILM_TRACK_H * clampAspect(width, height)));
}

/** Which sprite tile each slot of a strip `trackWidth` wide shows: the frame at its centre. */
export function filmTiles(
  trackWidth: number,
  tileW: number,
  durationMs: number,
  tileAt: ((ms: number) => number) | null,
): (number | null)[] {
  const n = Math.max(1, Math.ceil(trackWidth / Math.max(1, tileW)));
  return Array.from({ length: n }, (_, i) => {
    if (!tileAt) return null;
    const frac = Math.min(1, ((i + 0.5) * tileW) / Math.max(1, trackWidth));
    return tileAt(frac * Math.max(0, durationMs));
  });
}

export function cutsTotalMs(cuts: [number, number][]): number {
  return cuts.reduce((acc, [a, b]) => acc + Math.max(0, b - a), 0);
}

export function trimmedDurationMs(trim: VideoTrimRange): number {
  return editSegments(trim).reduce((acc, [a, b]) => acc + (b - a), 0);
}

export function silenceSummary(trim: VideoTrimRange, demo = false): string | null {
  const n = trim.cuts.length;
  if (n === 0) return null;
  const saved = (cutsTotalMs(trim.cuts) / 1000).toFixed(1);
  return `${demo ? "Sample: " : ""}${n} pause${n === 1 ? "" : "s"} marked · ${saved}s saved`;
}

export function isTrimDirty(trim: VideoTrimRange, durationMs: number): boolean {
  return trim.start_ms !== 0 || trim.end_ms !== durationMs || trim.cuts.length > 0;
}

export function nextSpeed(speed: number): number {
  return SPEEDS[(SPEEDS.indexOf(speed) + 1) % SPEEDS.length] ?? 1;
}

export function clampTimelineZoom(z: number): number {
  return Math.max(TL_ZOOM_MIN, Math.min(TL_ZOOM_MAX, Math.round(z * 4) / 4));
}

/** Closer than this, two ranges' centres would share one hit target. */
export const DENSE_RANGE_PX = 12;
/** A group never grows wider than this, so it zooms to where it was pressed. */
export const RANGE_GROUP_MAX_PX = 96;

export interface RangeGroup<T> {
  items: T[];
  startMs: number;
  endMs: number;
}

/**
 * Chains ranges whose centres sit within `minGapPx` of the previous one at this scale, so a
 * dense run becomes one target no wider than `maxPx`. A lone range stays a group of one;
 * timestamps are untouched.
 */
export function groupDenseRanges<T extends { start_ms: number; end_ms: number }>(
  ranges: readonly T[],
  pxPerMs: number,
  minGapPx = DENSE_RANGE_PX,
  maxPx = RANGE_GROUP_MAX_PX,
): RangeGroup<T>[] {
  const sorted = ranges.toSorted((a, b) => a.start_ms - b.start_ms || a.end_ms - b.end_ms);
  const groups: RangeGroup<T>[] = [];
  let lastCentre = Number.NEGATIVE_INFINITY;
  for (const r of sorted) {
    const centre = ((r.start_ms + r.end_ms) / 2) * pxPerMs;
    const cur = groups.at(-1);
    const fits = cur && (Math.max(cur.endMs, r.end_ms) - cur.startMs) * pxPerMs <= maxPx;
    if (cur && fits && centre - lastCentre < minGapPx) {
      cur.items.push(r);
      cur.startMs = Math.min(cur.startMs, r.start_ms);
      cur.endMs = Math.max(cur.endMs, r.end_ms);
    } else {
      groups.push({ items: [r], startMs: r.start_ms, endMs: r.end_ms });
    }
    lastCentre = centre;
  }
  return groups;
}

/** The zoom that frames `startMs..endMs`, and always at least doubles so each press gets closer. */
export function zoomToFit(
  startMs: number,
  endMs: number,
  totalMs: number,
  current: number,
): number {
  const span = Math.max(1, endMs - startMs);
  return clampTimelineZoom(Math.max(current * 2, totalMs / (span * 1.4)));
}

export function steppedTimelineZoom(z: number, dir: 1 | -1, factor = 1.5): number {
  return clampTimelineZoom(dir > 0 ? z * factor : z / factor);
}

export function frameMs(fps: number): number {
  return 1000 / Math.max(1, Number.isFinite(fps) ? fps : 60);
}

export function frameStepTarget(ms: number, frames: number, fps: number): number {
  const f = frameMs(fps);
  return (Math.round(ms / f) + frames) * f;
}

export function reverseTarget(ms: number, cuts: [number, number][]): number {
  for (const [start, end] of cuts) {
    if (ms >= start && ms < end) return Math.max(0, start - 1);
  }
  return ms;
}

/** Where reverse playback lands after `dtMs` of wall time, at the speed under the playhead. */
export function reverseStepTarget(
  playheadMs: number,
  dtMs: number,
  shuttleRate: number,
  trim: VideoTrimRange,
): number {
  return reverseTarget(
    playheadMs - dtMs * shuttleRate * speedAtSourceMs(playheadMs, trim),
    trim.cuts,
  );
}

export const MAX_MEDIA_RATE = 16;

/** The media element rate: the speed under the playhead, doubled while held, times the shuttle. */
export function mediaPlaybackRate(
  speed: number,
  holdRate: number | null,
  shuttle: { dir: number; rate: number },
): number {
  const base = speed * (holdRate ?? 1);
  return Math.min(MAX_MEDIA_RATE, shuttle.dir > 0 ? base * shuttle.rate : base);
}

export const MIX_NUDGE_MS = 60;
export const MIX_RESEEK_MS = 220;
export const MIX_NUDGE = 0.015;

/** How the voice-over mix catches up when it drifts from the picture (`driftMs` = mix − picture). */
export function mixDriftCorrection(driftMs: number): { reseek: boolean; factor: number } {
  const off = Math.abs(driftMs);
  if (off > MIX_RESEEK_MS) return { reseek: true, factor: 1 };
  if (off > MIX_NUDGE_MS)
    return { reseek: false, factor: driftMs > 0 ? 1 - MIX_NUDGE : 1 + MIX_NUDGE };
  return { reseek: false, factor: 1 };
}

/** A monitor track's own clock for a source time; a track that started late holds its first frame. */
export function monitorTrackMs(
  sourceMs: number,
  track: Pick<MonitorTrack, "first_frame_offset_ms"> | null | undefined,
): number {
  return Math.max(0, sourceMs - (track?.first_frame_offset_ms ?? 0));
}

export function nextShuttle(
  cur: { dir: -1 | 0 | 1; rate: number },
  dir: -1 | 1,
  max: number,
): { dir: -1 | 1; rate: number } {
  return { dir, rate: cur.dir === dir ? Math.min(max, cur.rate * 2) : 1 };
}

export function wheelZoomAnchor(
  clientX: number,
  content: { left: number; width: number },
  viewportLeft: number,
): { frac: number; offset: number } {
  const frac = Math.max(0, Math.min(1, (clientX - content.left) / Math.max(1, content.width)));
  return { frac, offset: clientX - viewportLeft };
}

export function timelineZoomLabel(z: number): string {
  return `${z.toFixed(z % 1 === 0 ? 0 : 2)}×`;
}

export function pctOf(ms: number, totalDur: number): string {
  return `${(ms / Math.max(1, totalDur)) * 100}%`;
}

export function aimViewportStyle(zoom: ZoomKeyframe, geo: OutputGeometry) {
  const s = Math.max(1, zoom.scale);
  const vw = geo.frameW / s;
  const vh = geo.frameH / s;
  const cx = Math.max(vw / 2, Math.min(geo.frameW - vw / 2, zoom.target_x * geo.frameW));
  const cy = Math.max(vh / 2, Math.min(geo.frameH - vh / 2, zoom.target_y * geo.frameH));
  return {
    left: `${((geo.frameX + cx - vw / 2) / geo.outW) * 100}%`,
    top: `${((geo.frameY + cy - vh / 2) / geo.outH) * 100}%`,
    width: `${(vw / geo.outW) * 100}%`,
    height: `${(vh / geo.outH) * 100}%`,
  };
}

/** Shortest zoom the range editor allows, in milliseconds. */
export const MIN_ZOOM_MS = 400;

function subtractCuts(
  start: number,
  end: number,
  cuts: readonly (readonly [number, number])[],
): [number, number][] {
  const pieces: [number, number][] = [];
  let cursor = start;
  for (const [ca, cb] of cuts.toSorted((x, y) => x[0] - y[0])) {
    if (cb <= cursor || ca >= end) continue;
    if (ca > cursor) pieces.push([cursor, ca]);
    cursor = Math.max(cursor, cb);
  }
  if (cursor < end) pieces.push([cursor, end]);
  return pieces;
}

export function detectQuietSpans(
  peaks: number[] | null,
  totalDur: number,
  trim: Pick<VideoTrimRange, "start_ms" | "end_ms" | "cuts">,
  threshold = 0.055,
  minSpanMs = 650,
): [number, number][] {
  if (!peaks || peaks.length < 8 || totalDur <= minSpanMs) return [];
  const bucketMs = totalDur / peaks.length;
  const spans: [number, number][] = [];
  let runStart = -1;
  const flush = (endIdx: number) => {
    if (runStart < 0) return;
    const s = Math.max(trim.start_ms, Math.round(runStart * bucketMs));
    const e = Math.min(trim.end_ms, Math.round(endIdx * bucketMs));
    runStart = -1;
    for (const piece of subtractCuts(s, e, trim.cuts)) {
      if (piece[1] - piece[0] >= minSpanMs) spans.push(piece);
    }
  };
  for (let i = 0; i < peaks.length; i++) {
    if ((peaks[i] ?? 0) < threshold) {
      if (runStart < 0) runStart = i;
    } else {
      flush(i);
    }
  }
  flush(peaks.length);
  return spans.slice(0, 24);
}

export function snapTimeMs(
  ms: number,
  targets: readonly number[],
  thresholdMs: number,
): { ms: number; snappedTo: number | null } {
  let best: number | null = null;
  let bestDist = thresholdMs;
  for (const t of targets) {
    const d = Math.abs(t - ms);
    if (d <= bestDist) {
      bestDist = d;
      best = t;
    }
  }
  return best !== null ? { ms: best, snappedTo: best } : { ms, snappedTo: null };
}

export type BlockDragMode = "move" | "start" | "end";

export function clampRangeDrag(
  mode: BlockDragMode,
  origStart: number,
  origEnd: number,
  deltaMs: number,
  minDur: number,
  boundStart: number,
  boundEnd: number,
  snapTargets: readonly number[],
  snapThresholdMs: number,
): { start: number; end: number; snapMs: number | null } {
  const dur = Math.min(
    Math.max(minDur, origEnd - origStart),
    Math.max(minDur, boundEnd - boundStart),
  );
  if (mode === "move") {
    const rawStart = Math.max(boundStart, Math.min(boundEnd - dur, origStart + deltaMs));
    const sSnap = snapTimeMs(rawStart, snapTargets, snapThresholdMs);
    if (sSnap.snappedTo !== null && sSnap.ms + dur <= boundEnd && sSnap.ms >= boundStart) {
      return {
        start: Math.round(sSnap.ms),
        end: Math.round(sSnap.ms + dur),
        snapMs: sSnap.snappedTo,
      };
    }
    const eSnap = snapTimeMs(rawStart + dur, snapTargets, snapThresholdMs);
    if (eSnap.snappedTo !== null && eSnap.ms - dur >= boundStart && eSnap.ms <= boundEnd) {
      return {
        start: Math.round(eSnap.ms - dur),
        end: Math.round(eSnap.ms),
        snapMs: eSnap.snappedTo,
      };
    }
    return { start: Math.round(rawStart), end: Math.round(rawStart + dur), snapMs: null };
  }
  if (mode === "start") {
    const raw = Math.max(boundStart, Math.min(origEnd - minDur, origStart + deltaMs));
    const snapped = snapTimeMs(raw, snapTargets, snapThresholdMs);
    const start = Math.max(boundStart, Math.min(origEnd - minDur, Math.round(snapped.ms)));
    return { start, end: origEnd, snapMs: snapped.snappedTo };
  }
  const raw = Math.min(boundEnd, Math.max(origStart + minDur, origEnd + deltaMs));
  const snapped = snapTimeMs(raw, snapTargets, snapThresholdMs);
  const end = Math.min(boundEnd, Math.max(origStart + minDur, Math.round(snapped.ms)));
  return { start: origStart, end, snapMs: snapped.snappedTo };
}

export const NUDGE_MS = 100;
export const NUDGE_FAST_MS = 1000;

/**
 * Arrow-key edit of a timeline range: ←/→ move it, Shift makes the step a second, Alt moves
 * only the end and Ctrl/⌘ only the start. Null for any other key.
 */
export function nudgeRange(
  key: { key: string; shiftKey: boolean; altKey: boolean; ctrlKey: boolean; metaKey: boolean },
  start: number,
  end: number,
  minDur: number,
  boundStart: number,
  boundEnd: number,
): { start: number; end: number } | null {
  if (key.key !== "ArrowLeft" && key.key !== "ArrowRight") return null;
  const step = (key.key === "ArrowLeft" ? -1 : 1) * (key.shiftKey ? NUDGE_FAST_MS : NUDGE_MS);
  const mode: BlockDragMode = key.altKey ? "end" : key.ctrlKey || key.metaKey ? "start" : "move";
  const res = clampRangeDrag(mode, start, end, step, minDur, boundStart, boundEnd, [], 0);
  return { start: res.start, end: res.end };
}

export function markerStopsOf(project: VideoProject): number[] {
  const pts = new Set<number>([project.trim.start_ms, project.trim.end_ms]);
  for (const [a, b] of project.trim.cuts) {
    pts.add(a);
    pts.add(b);
  }
  for (const r of project.trim.speed_ramps ?? []) {
    pts.add(r.start_ms);
    pts.add(r.end_ms);
  }
  for (const z of project.zooms) pts.add(z.start_ms);
  for (const ch of project.chapters ?? []) pts.add(ch.t_ms);
  for (const c of project.captions ?? []) pts.add(c.start_ms);
  for (const kf of project.webcam?.keyframes ?? []) pts.add(kf.start_ms);
  return [...pts]
    .filter((v) => v >= project.trim.start_ms && v <= project.trim.end_ms)
    .toSorted((a, b) => a - b);
}

export function snapTargetsOf(project: VideoProject, playheadMs: number): number[] {
  const pts = new Set<number>(markerStopsOf(project));
  for (const z of project.zooms) pts.add(z.end_ms);
  for (const r of project.trim.speed_ramps ?? []) pts.add(r.end_ms);
  for (const c of project.captions ?? []) pts.add(c.end_ms);
  for (const kf of project.webcam?.keyframes ?? []) pts.add(kf.end_ms);
  for (const m of project.annotations ?? []) {
    pts.add(m.start_ms);
    pts.add(m.end_ms);
  }
  pts.add(Math.round(playheadMs));
  return [...pts].toSorted((a, b) => a - b);
}
