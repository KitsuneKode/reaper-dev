import type { CaptionCue } from "../../lib/types";

export interface TranscriptWordToken {
  id: string;
  cueId: string;
  word: string;
  startMs: number;
  endMs: number;
  isFiller: boolean;
  isCut: boolean;
}

export interface TranscriptPauseGap {
  startMs: number;
  endMs: number;
  durationMs: number;
  isCut: boolean;
}

export type CutRange = [number, number];

export const CUT_MERGE_TOLERANCE_MS = 40;
export const CUT_SLIVER_MS = 20;
export const DEFAULT_PAUSE_MIN_GAP_MS = 700;
export const DEFAULT_PAUSE_PAD_MS = 140;

const FILLER_WORDS = new Set([
  "um",
  "umm",
  "uh",
  "uhh",
  "uhm",
  "er",
  "erm",
  "ah",
  "hmm",
  "mm",
  "like",
  "basically",
  "actually",
  "literally",
  "you know",
  "i mean",
  "sort of",
  "kind of",
]);

const ELONGATED_HESITATION = /^(?:u+m+|u+h+m*|e+r+m*|a+h+|h+m+|m{2,})$/;

export function normalizeWord(word: string): string {
  return word
    .toLowerCase()
    .replaceAll(/[’`]/g, "'")
    .replaceAll(/[^\p{L}\p{N}' ]+/gu, " ")
    .replaceAll(/\s+/g, " ")
    .trim();
}

export function isFillerWord(word: string): boolean {
  const norm = normalizeWord(word);
  if (!norm) return false;
  return FILLER_WORDS.has(norm) || ELONGATED_HESITATION.test(norm);
}

function isValidRange(range: readonly number[]): boolean {
  const [start = Number.NaN, end = Number.NaN] = range;
  return Number.isFinite(start) && Number.isFinite(end) && end > start;
}

export function mergeCutRanges(cuts: readonly (readonly [number, number])[]): CutRange[] {
  const sorted = cuts
    .filter(isValidRange)
    .map(([s, e]): CutRange => [s, e])
    .toSorted((a, b) => a[0] - b[0] || a[1] - b[1]);
  const merged: CutRange[] = [];
  for (const range of sorted) {
    const last = merged.at(-1);
    if (last && range[0] <= last[1] + CUT_MERGE_TOLERANCE_MS) {
      last[1] = Math.max(last[1], range[1]);
    } else {
      merged.push(range);
    }
  }
  return merged;
}

export function addCutRange(
  cuts: readonly (readonly [number, number])[],
  range: readonly [number, number],
): CutRange[] {
  return mergeCutRanges([...cuts, range]);
}

export function removeCutRange(
  cuts: readonly (readonly [number, number])[],
  range: readonly [number, number],
): CutRange[] {
  const merged = mergeCutRanges(cuts);
  if (!isValidRange(range)) return merged;
  const [start, end] = range;
  const out: CutRange[] = [];
  for (const [cs, ce] of merged) {
    if (ce <= start || cs >= end) {
      out.push([cs, ce]);
      continue;
    }
    if (start - cs >= CUT_SLIVER_MS) out.push([cs, start]);
    if (ce - end >= CUT_SLIVER_MS) out.push([end, ce]);
  }
  return out;
}

export function cutCoverage(
  cuts: readonly (readonly [number, number])[],
  startMs: number,
  endMs: number,
): number {
  const span = endMs - startMs;
  if (span <= 0) {
    return cuts.some(([s, e]) => startMs >= s && startMs < e) ? 1 : 0;
  }
  let covered = 0;
  for (const [s, e] of cuts) {
    covered += Math.max(0, Math.min(e, endMs) - Math.max(s, startMs));
  }
  return Math.min(1, covered / span);
}

const isCovered = (cuts: readonly CutRange[], startMs: number, endMs: number) =>
  cutCoverage(cuts, startMs, endMs) >= 0.5;

interface RawWord {
  word: string;
  startMs: number;
  endMs: number;
}

function cueWords(cue: CaptionCue): RawWord[] {
  const timed = (cue.words ?? []).filter((w) => w.word.trim());
  if (timed.length > 0) {
    return timed.map((w) => ({
      word: w.word.trim(),
      startMs: w.start_ms,
      endMs: Math.max(w.start_ms, w.end_ms),
    }));
  }
  const parts = cue.text.split(/\s+/).filter(Boolean);
  const span = Math.max(0, cue.end_ms - cue.start_ms);
  return parts.map((word, idx) => ({
    word,
    startMs: Math.round(cue.start_ms + (idx / parts.length) * span),
    endMs: Math.round(cue.start_ms + ((idx + 1) / parts.length) * span),
  }));
}

export function flattenTranscriptWords(
  captions: readonly CaptionCue[],
  cuts: readonly (readonly [number, number])[],
): TranscriptWordToken[] {
  const merged = mergeCutRanges(cuts);
  const ordered = captions.toSorted((a, b) => a.start_ms - b.start_ms);
  return ordered.flatMap((cue) =>
    cueWords(cue).map((w, idx) => ({
      id: `${cue.id}:${idx}`,
      cueId: cue.id,
      word: w.word,
      startMs: w.startMs,
      endMs: w.endMs,
      isFiller: isFillerWord(w.word),
      isCut: isCovered(merged, w.startMs, w.endMs),
    })),
  );
}

export function detectTranscriptPauses(
  words: readonly TranscriptWordToken[],
  cuts: readonly (readonly [number, number])[],
  minGapMs = DEFAULT_PAUSE_MIN_GAP_MS,
  padMs = DEFAULT_PAUSE_PAD_MS,
): TranscriptPauseGap[] {
  const merged = mergeCutRanges(cuts);
  const pauses: TranscriptPauseGap[] = [];
  for (let i = 1; i < words.length; i++) {
    const prev = words[i - 1];
    const next = words[i];
    if (!prev || !next) continue;
    if (next.startMs - prev.endMs < minGapMs) continue;
    const startMs = prev.endMs + padMs;
    const endMs = next.startMs - padMs;
    if (endMs <= startMs) continue;
    pauses.push({
      startMs,
      endMs,
      durationMs: endMs - startMs,
      isCut: isCovered(merged, startMs, endMs),
    });
  }
  return pauses;
}

export function toggleWordCut(
  cuts: readonly (readonly [number, number])[],
  word: Pick<TranscriptWordToken, "startMs" | "endMs" | "isCut">,
): CutRange[] {
  const range: CutRange = [word.startMs, word.endMs];
  return word.isCut ? removeCutRange(cuts, range) : addCutRange(cuts, range);
}

export function togglePauseCut(
  cuts: readonly (readonly [number, number])[],
  pause: Pick<TranscriptPauseGap, "startMs" | "endMs" | "isCut">,
): CutRange[] {
  return toggleWordCut(cuts, pause);
}

export function cutAllFillers(
  words: readonly TranscriptWordToken[],
  cuts: readonly (readonly [number, number])[],
): CutRange[] {
  const fillers = words
    .filter((w) => w.isFiller && !w.isCut)
    .map((w): CutRange => [w.startMs, w.endMs]);
  return mergeCutRanges([...cuts, ...fillers]);
}

export function tightenAllPauses(
  pauses: readonly TranscriptPauseGap[],
  cuts: readonly (readonly [number, number])[],
): CutRange[] {
  const open = pauses.filter((p) => !p.isCut).map((p): CutRange => [p.startMs, p.endMs]);
  return mergeCutRanges([...cuts, ...open]);
}

export function totalCutMs(cuts: readonly (readonly [number, number])[]): number {
  return mergeCutRanges(cuts).reduce((sum, [s, e]) => sum + (e - s), 0);
}

export function uncutFillerMs(words: readonly TranscriptWordToken[]): number {
  return words
    .filter((w) => w.isFiller && !w.isCut)
    .reduce((sum, w) => sum + (w.endMs - w.startMs), 0);
}

export function uncutPauseMs(pauses: readonly TranscriptPauseGap[]): number {
  return pauses.filter((p) => !p.isCut).reduce((sum, p) => sum + p.durationMs, 0);
}

export function formatSavedTime(ms: number): string {
  return `−${(Math.max(0, ms) / 1000).toFixed(1)}s`;
}

export function formatPauseLength(ms: number): string {
  return `${(Math.max(0, ms) / 1000).toFixed(1)}s`;
}

export function findActiveWordId(
  words: readonly TranscriptWordToken[],
  playheadMs: number,
): string | null {
  let lo = 0;
  let hi = words.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const w = words[mid];
    if (!w) return null;
    if (playheadMs < w.startMs) hi = mid - 1;
    else if (playheadMs >= w.endMs) lo = mid + 1;
    else return w.id;
  }
  return null;
}

export function pausesByPrecedingWord(
  words: readonly TranscriptWordToken[],
  pauses: readonly TranscriptPauseGap[],
): Map<string, TranscriptPauseGap> {
  const out = new Map<string, TranscriptPauseGap>();
  let w = 0;
  for (const pause of pauses) {
    while ((words[w + 1]?.endMs ?? Infinity) <= pause.startMs) w++;
    const prev = words[w];
    if (prev && prev.endMs <= pause.startMs) out.set(prev.id, pause);
  }
  return out;
}

function runMatches(words: readonly TranscriptWordToken[], at: number, terms: readonly string[]) {
  return terms.every((term, k) => {
    const word = words[at + k];
    if (!word) return false;
    const norm = normalizeWord(word.word);
    return k === terms.length - 1 ? norm.startsWith(term) : norm === term;
  });
}

export function findMatchingWordIds(
  words: readonly TranscriptWordToken[],
  query: string,
): Set<string> {
  const terms = normalizeWord(query).split(" ").filter(Boolean);
  const ids = new Set<string>();
  if (terms.length === 0) return ids;
  for (let i = 0; i < words.length; i++) {
    if (!runMatches(words, i, terms)) continue;
    for (const word of words.slice(i, i + terms.length)) ids.add(word.id);
  }
  return ids;
}

export interface TranscriptCueGroup {
  cueId: string;
  startMs: number;
  words: TranscriptWordToken[];
}

export function groupWordsByCue(words: readonly TranscriptWordToken[]): TranscriptCueGroup[] {
  const groups: TranscriptCueGroup[] = [];
  for (const word of words) {
    const last = groups.at(-1);
    if (last && last.cueId === word.cueId) last.words.push(word);
    else groups.push({ cueId: word.cueId, startMs: word.startMs, words: [word] });
  }
  return groups;
}
