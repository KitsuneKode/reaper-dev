import { outputToSourceMs, sourceToOutputMs } from "../../lib/spring";
import type { AudioMixConfig, VideoTrimRange, VoiceOverClip } from "../../lib/types";

export const COUNT_IN = 3;
export const MIN_TAKE_MS = 400;

export type NewTake = Pick<VoiceOverClip, "id" | "path" | "start_ms" | "duration_ms">;
type Timed = Pick<VoiceOverClip, "start_ms" | "duration_ms" | "in_ms" | "out_ms">;

export interface TakeSpan {
  outStart: number;
  outEnd: number;
  srcStart: number;
  srcEnd: number;
}

function legacySpeed(trim: VideoTrimRange): number {
  return Math.max(0.25, Math.min(4, Number.isFinite(trim.speed) ? trim.speed : 1));
}

/** Old takes stored wall time × the project speed; read them as real time on the output clock. */
export function migrateTake(clip: VoiceOverClip, trim: VideoTrimRange): VoiceOverClip {
  if (clip.anchor === "output") return clip;
  return {
    ...clip,
    anchor: "output",
    duration_ms: Math.round(clip.duration_ms / legacySpeed(trim)),
  };
}

export function migrateTakes(
  clips: VoiceOverClip[] | undefined,
  trim: VideoTrimRange,
): VoiceOverClip[] {
  const list = clips ?? [];
  return list.every((c) => c.anchor === "output") ? list : list.map((c) => migrateTake(c, trim));
}

export function isActive(clip: Pick<VoiceOverClip, "active">): boolean {
  return clip.active !== false;
}

export function activeTakes(clips: VoiceOverClip[]): VoiceOverClip[] {
  return clips.filter(isActive);
}

export function takeLength(clip: Pick<VoiceOverClip, "duration_ms" | "in_ms" | "out_ms">): number {
  const end = Math.min(clip.out_ms ?? clip.duration_ms, clip.duration_ms);
  return Math.max(0, end - (clip.in_ms ?? 0));
}

export function takeSpan(clip: Timed, trim: VideoTrimRange): TakeSpan {
  const outStart = sourceToOutputMs(clip.start_ms, trim);
  const outEnd = outStart + takeLength(clip);
  return {
    outStart,
    outEnd,
    srcStart: outputToSourceMs(outStart, trim),
    srcEnd: outputToSourceMs(outEnd, trim),
  };
}

/** Seconds into the take's file at an output time, or null when it is silent there. */
export function voiceOverCursor(
  clip: Timed,
  outputMs: number,
  trim: VideoTrimRange,
): number | null {
  const offset = outputMs - sourceToOutputMs(clip.start_ms, trim);
  if (offset < 0 || offset >= takeLength(clip)) return null;
  return (offset + (clip.in_ms ?? 0)) / 1000;
}

export function takeLanes(
  clips: (Timed & Pick<VoiceOverClip, "id">)[],
  trim: VideoTrimRange,
): Map<string, 0 | 1> {
  const lanes = new Map<string, 0 | 1>();
  const ends: [number, number] = [Number.NEGATIVE_INFINITY, Number.NEGATIVE_INFINITY];
  const spans = clips.map((c) => ({ id: c.id, ...takeSpan(c, trim) }));
  for (const s of spans.toSorted((a, b) => a.outStart - b.outStart)) {
    const lane: 0 | 1 = s.outStart >= ends[0] ? 0 : 1;
    lanes.set(s.id, lane);
    ends[lane] = Math.max(ends[lane], s.outEnd);
  }
  return lanes;
}

function groupKey(clip: Pick<VoiceOverClip, "id" | "group">): string {
  return clip.group ?? clip.id;
}

export function overlapsOnOutput(a: Timed, b: Timed, trim: VideoTrimRange): boolean {
  const x = takeSpan(a, trim);
  const y = takeSpan(b, trim);
  return x.outStart < y.outEnd && y.outStart < x.outEnd;
}

function byStart(a: VoiceOverClip, b: VoiceOverClip): number {
  return a.start_ms - b.start_ms || (a.take ?? 1) - (b.take ?? 1);
}

/**
 * Adds a take. Active takes it overlaps on the output clock become alternates in one group
 * with it, and the new take is the active one; nothing is deleted.
 */
export function withTake(
  clips: VoiceOverClip[] | undefined,
  take: NewTake,
  trim: VideoTrimRange,
): { clips: VoiceOverClip[]; replaced: number } {
  const all = clips ?? [];
  const hit = all.filter((c) => isActive(c) && overlapsOnOutput(c, take, trim));
  const keys = new Set(hit.map(groupKey));
  const first = hit[0];
  const group = first ? groupKey(first) : take.id;
  const number = all
    .filter((c) => keys.has(groupKey(c)))
    .reduce((n, c) => Math.max(n, c.take ?? 1), 0);
  const retire = (c: VoiceOverClip): VoiceOverClip => ({
    ...c,
    group,
    take: c.take ?? 1,
    active: false,
  });
  const kept = all.map((c) => (keys.has(groupKey(c)) ? retire(c) : c));
  const added: VoiceOverClip = {
    ...take,
    anchor: "output",
    gain: first?.gain ?? 1,
    group,
    take: number + 1,
    active: true,
  };
  return { clips: [...kept, added].toSorted(byStart), replaced: hit.length };
}

export function takeName(clip: Pick<VoiceOverClip, "take">, groupSize: number): string {
  return groupSize > 1 ? `Take ${clip.take ?? 1}` : "Voice-over";
}

export function takesInGroup(clips: VoiceOverClip[], id: string): VoiceOverClip[] {
  const target = clips.find((c) => c.id === id);
  if (!target) return [];
  const key = groupKey(target);
  return clips.filter((c) => groupKey(c) === key).toSorted((a, b) => (a.take ?? 1) - (b.take ?? 1));
}

export function chooseTake(clips: VoiceOverClip[], id: string): VoiceOverClip[] {
  const target = clips.find((c) => c.id === id);
  if (!target) return clips;
  const key = groupKey(target);
  return clips.map((c) => (groupKey(c) === key ? { ...c, active: c.id === id } : c));
}

/** Removes a take; when it was the active one, the newest alternate in its group takes over. */
export function removeTake(clips: VoiceOverClip[] | undefined, id: string): VoiceOverClip[] {
  const all = clips ?? [];
  const target = all.find((c) => c.id === id);
  const rest = all.filter((c) => c.id !== id);
  if (!target || !isActive(target)) return rest;
  const key = groupKey(target);
  let heir: VoiceOverClip | null = null;
  for (const c of rest) {
    if (groupKey(c) === key && (!heir || (c.take ?? 1) > (heir.take ?? 1))) heir = c;
  }
  const chosen = heir?.id;
  return chosen ? rest.map((c) => (c.id === chosen ? { ...c, active: true } : c)) : rest;
}

/**
 * The take with one edge moved to `outputMs` on the output clock. The kept audio stays
 * where it plays: trimming the start moves the take's anchor along with it.
 */
export function trimTakeEdge(
  clip: VoiceOverClip,
  side: "start" | "end",
  outputMs: number,
  trim: VideoTrimRange,
): VoiceOverClip {
  const span = takeSpan(clip, trim);
  const inMs = clip.in_ms ?? 0;
  const outMs = inMs + takeLength(clip);
  const fileMs = inMs + (outputMs - span.outStart);
  if (side === "end") {
    const out = Math.round(Math.min(clip.duration_ms, Math.max(inMs + MIN_TAKE_MS, fileMs)));
    return { ...clip, out_ms: out >= clip.duration_ms ? undefined : out };
  }
  const nextIn = Math.round(Math.max(0, Math.min(outMs - MIN_TAKE_MS, fileMs)));
  if (nextIn === inMs) return clip;
  return {
    ...clip,
    in_ms: nextIn > 0 ? nextIn : undefined,
    start_ms: Math.round(outputToSourceMs(span.outStart + nextIn - inMs, trim)),
  };
}

export function setTakeTrim(
  clips: VoiceOverClip[],
  id: string,
  next: Pick<VoiceOverClip, "start_ms" | "in_ms" | "out_ms">,
): VoiceOverClip[] {
  return clips.map((c) =>
    c.id === id ? { ...c, start_ms: next.start_ms, in_ms: next.in_ms, out_ms: next.out_ms } : c,
  );
}

export function setTakeGain(clips: VoiceOverClip[], id: string, gain: number): VoiceOverClip[] {
  const g = Math.max(0, Math.min(2, Number.isFinite(gain) ? gain : 1));
  return clips.map((c) => (c.id === id ? { ...c, gain: g } : c));
}

export type TrackAudition = Pick<AudioMixConfig, "voiceover_mute" | "voiceover_solo">;

/** Mute and solo are exclusive: turning one on turns the other off. */
export function audition(current: TrackAudition, change: "mute" | "solo"): TrackAudition {
  return change === "mute"
    ? { voiceover_mute: !current.voiceover_mute, voiceover_solo: false }
    : { voiceover_solo: !current.voiceover_solo, voiceover_mute: false };
}

export function levelFromSamples(samples: Float32Array): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (const v of samples) sum += v * v;
  const rms = Math.sqrt(sum / samples.length);
  return Math.min(1, rms * 4);
}

export function takeLabel(ms: number): string {
  const s = Math.max(0, Math.round(ms / 100) / 10);
  return s < 60
    ? `${s.toFixed(1)}s`
    : `${Math.floor(s / 60)}:${String(Math.floor(s % 60)).padStart(2, "0")}`;
}

export function gainLabel(gain: number): string {
  if (gain <= 0) return "Silent";
  const db = 20 * Math.log10(gain);
  if (Math.abs(db) < 0.05) return "0 dB";
  return `${db > 0 ? "+" : "−"}${Math.abs(db).toFixed(1)} dB`;
}
