import { timedSegments } from "../../lib/spring";
import type { CaptionCue, VideoProject, VideoTrimRange, ZoomKeyframe } from "../../lib/types";
import type { OutputGeometry } from "../composite";

export const MIN_TRIM_MS = 400;
const ZOOM_LENGTH_MS = 2400;
const MIN_ZOOM_MS = 600;
export const PAUSE_CUT_MS = 600;
export const SEGMENT_CUT_MS = 2000;
const MIN_CUT_MS = 200;

type Cut = [number, number];

function sameSegments(a: VideoTrimRange, b: VideoTrimRange): boolean {
  return JSON.stringify(timedSegments(a)) === JSON.stringify(timedSegments(b));
}

export function applyVideoPatch(cur: VideoProject, patch: Partial<VideoProject>): VideoProject {
  const next = { ...cur, ...patch };
  if (patch.trim && next.preview_audio_path && !sameSegments(patch.trim, cur.trim)) {
    next.preview_audio_path = null;
  }
  return next;
}

/** The undo key for a continuous control: the setting group and the fields it changes. */
export function fieldsKey(scope: string, patch: object): string {
  return `${scope}:${Object.keys(patch).toSorted().join(",")}`;
}

/**
 * Edits merge into one undo step only when both name the same continuous control. Adding,
 * deleting and cutting pass no key, so two of them in quick succession stay two steps.
 */
export function shouldCoalesce(
  prevKey: string | undefined,
  key: string | undefined,
  elapsedMs: number,
  windowMs: number,
): boolean {
  return key !== undefined && prevKey === key && elapsedMs <= windowMs;
}

export function zoomAtPlayhead(
  playheadMs: number,
  trim: VideoTrimRange,
  id: string,
): ZoomKeyframe | null {
  const start = Math.max(trim.start_ms, Math.round(playheadMs));
  const end = Math.min(trim.end_ms, start + ZOOM_LENGTH_MS);
  if (end - start < MIN_ZOOM_MS) return null;
  return {
    id,
    start_ms: start,
    end_ms: end,
    target_x: 0.5,
    target_y: 0.5,
    scale: 1.6,
    easing: "smooth",
    auto: false,
  };
}

export function insertZoom(zooms: ZoomKeyframe[], zoom: ZoomKeyframe): ZoomKeyframe[] {
  return [...zooms, zoom].toSorted((a, b) => a.start_ms - b.start_ms);
}

export function cutsWithPauseAt(trim: VideoTrimRange, playheadMs: number): Cut[] | null {
  const t = Math.round(playheadMs);
  const end = Math.min(trim.end_ms, t + PAUSE_CUT_MS);
  if (end - t < MIN_CUT_MS) return null;
  if (trim.cuts.some(([a, b]) => a === t && b === end)) return null;
  return uniqueCuts([...trim.cuts, [t, end]]);
}

export function cutsWithSegmentAt(
  trim: VideoTrimRange,
  playheadMs: number,
  spanMs = SEGMENT_CUT_MS,
): Cut[] | null {
  const dur = Math.max(MIN_CUT_MS, Math.round(spanMs));
  const maxStart = Math.max(trim.start_ms, trim.end_ms - dur);
  const start = Math.max(trim.start_ms, Math.min(Math.round(playheadMs), maxStart));
  const end = Math.min(trim.end_ms, start + dur);
  if (end - start < MIN_CUT_MS) return null;
  if (trim.cuts.some(([a, b]) => a === start && b === end)) return null;
  return uniqueCuts([...trim.cuts, [start, end]]);
}

export function updateCutRangeIn(
  trim: VideoTrimRange,
  idx: number,
  startMs: number,
  endMs: number,
): Cut[] | null {
  if (idx < 0 || idx >= trim.cuts.length) return null;
  const a = Math.max(trim.start_ms, Math.min(trim.end_ms - MIN_CUT_MS, Math.round(startMs)));
  const b = Math.min(trim.end_ms, Math.max(a + MIN_CUT_MS, Math.round(endMs)));
  if (b - a < MIN_CUT_MS) return null;
  const next = trim.cuts.map((c, i): Cut => (i === idx ? [a, b] : c));
  return uniqueCuts(next);
}

export function uniqueCuts(cuts: readonly Cut[]): Cut[] {
  const sorted = cuts.toSorted((a, b) => a[0] - b[0] || a[1] - b[1]);
  return sorted.filter((c, i) => {
    const prev = sorted[i - 1];
    return !prev || prev[0] !== c[0] || prev[1] !== c[1];
  });
}

export function trimAtPlayhead(
  side: "in" | "out",
  playheadMs: number,
  trim: VideoTrimRange,
): VideoTrimRange | null {
  const t = Math.round(playheadMs);
  if (side === "in") return t < trim.end_ms - MIN_TRIM_MS ? { ...trim, start_ms: t } : null;
  return t > trim.start_ms + MIN_TRIM_MS ? { ...trim, end_ms: t } : null;
}

export function trimEdgeAt(
  side: "start" | "end",
  ms: number,
  trim: VideoTrimRange,
  durationMs: number,
): VideoTrimRange | null {
  const t = Math.round(ms);
  if (side === "start") {
    const v = Math.max(0, Math.min(trim.end_ms - MIN_TRIM_MS, t));
    return v === trim.start_ms ? null : { ...trim, start_ms: v };
  }
  const v = Math.min(durationMs, Math.max(trim.start_ms + MIN_TRIM_MS, t));
  return v === trim.end_ms ? null : { ...trim, end_ms: v };
}

export function resetTrim(trim: VideoTrimRange, durationMs: number): VideoTrimRange {
  return { ...trim, start_ms: 0, end_ms: durationMs, cuts: [] };
}

export function zoomFocusAt(
  ox: number,
  oy: number,
  geo: OutputGeometry,
  view: readonly [number, number, number, number] = [0, 0, 1, 1],
) {
  const fx = Math.max(0, Math.min(1, (ox - geo.frameX) / geo.frameW));
  const fy = Math.max(0, Math.min(1, (oy - geo.frameY) / geo.frameH));
  return {
    target_x: Math.max(0, Math.min(1, view[0] + fx * view[2])),
    target_y: Math.max(0, Math.min(1, view[1] + fy * view[3])),
  };
}

export interface BubbleRectLike {
  x: number;
  y: number;
  size: number;
}

export function bubbleGrabOffset(
  rect: BubbleRectLike | null,
  ox: number,
  oy: number,
): { dx: number; dy: number } | null {
  if (!rect) return null;
  const inside =
    ox >= rect.x && ox <= rect.x + rect.size && oy >= rect.y && oy <= rect.y + rect.size;
  if (!inside) return null;
  return { dx: ox - (rect.x + rect.size / 2), dy: oy - (rect.y + rect.size / 2) };
}

export function bubblePositionAt(
  ox: number,
  oy: number,
  grab: { dx: number; dy: number },
  geo: OutputGeometry,
) {
  return {
    x: Math.max(0.05, Math.min(0.95, (ox - grab.dx) / geo.outW)),
    y: Math.max(0.05, Math.min(0.95, (oy - grab.dy) / geo.outH)),
  };
}

export function initialPlayheadFrom(
  raw: string | null,
  trim: VideoTrimRange,
  demo: boolean,
): number {
  const parsed = raw === null ? Number.NaN : Number(raw);
  if (Number.isFinite(parsed) && parsed >= trim.start_ms && parsed < trim.end_ms) return parsed;
  const fallback = demo ? 1200 : trim.start_ms;
  return Math.max(trim.start_ms, Math.min(trim.end_ms, fallback));
}

export function shouldForgetPlayhead(ms: number, durationMs: number): boolean {
  return ms > durationMs * 0.96 || ms < 500;
}

export function retimeCue(cue: CaptionCue, startMs: number, endMs: number): CaptionCue {
  const span = Math.max(1, cue.end_ms - cue.start_ms);
  const dur = Math.max(1, endMs - startMs);
  const map = (t: number) =>
    Math.max(startMs, Math.min(endMs, Math.round(startMs + ((t - cue.start_ms) / span) * dur)));
  return {
    ...cue,
    start_ms: startMs,
    end_ms: endMs,
    words: (cue.words ?? []).map((w) => ({
      word: w.word,
      start_ms: map(w.start_ms),
      end_ms: map(w.end_ms),
    })),
  };
}
