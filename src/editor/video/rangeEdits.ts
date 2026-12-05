/** Anything on the timeline with a span: zooms, ramps, captions, camera layouts, marks. */
export interface Span {
  id: string;
  start_ms: number;
  end_ms: number;
}

/**
 * Where a copy of `src` goes: the first gap at or after its end that holds the whole span,
 * between the other spans of the same lane and before `boundEnd`; then the last such gap
 * before its start. Null when the lane has no room for it.
 */
export function copySlot(
  list: readonly Span[],
  src: Span,
  boundStart: number,
  boundEnd: number,
): { start_ms: number; end_ms: number } | null {
  const len = src.end_ms - src.start_ms;
  if (len <= 0) return null;
  const others = list.toSorted((a, b) => a.start_ms - b.start_ms);
  const clashes = (s: number) => others.some((o) => s < o.end_ms && s + len > o.start_ms);
  const edges = [src.end_ms, ...others.map((o) => o.end_ms)].filter((s) => s >= src.end_ms);
  for (const s of edges.toSorted((a, b) => a - b)) {
    if (s + len <= boundEnd && !clashes(s)) return { start_ms: s, end_ms: s + len };
  }
  const before = [src.start_ms, ...others.map((o) => o.start_ms)]
    .filter((e) => e <= src.start_ms)
    .toSorted((a, b) => b - a);
  for (const e of before) {
    const s = e - len;
    if (s >= boundStart && !clashes(s)) return { start_ms: s, end_ms: e };
  }
  return null;
}

/** The list with a copy of item `id` (new id `newId`) placed by `copySlot`, or null. */
export function duplicateIn<T extends Span>(
  list: readonly T[],
  id: string,
  newId: string,
  boundStart: number,
  boundEnd: number,
): { list: T[]; copy: T } | null {
  const src = list.find((x) => x.id === id);
  if (!src) return null;
  const slot = copySlot(list, src, boundStart, boundEnd);
  if (!slot) return null;
  const copy = { ...structuredClone(src), id: newId, ...slot };
  return { list: [...list, copy].toSorted((a, b) => a.start_ms - b.start_ms), copy };
}

export function withoutId<T extends { id: string }>(list: readonly T[], id: string): T[] {
  return list.filter((x) => x.id !== id);
}

export function patchById<T extends { id: string }>(
  list: readonly T[],
  id: string,
  patch: Partial<T>,
): T[] {
  return list.map((x) => (x.id === id ? { ...x, ...patch } : x));
}

/** A fresh id for a timeline item, readable in a project file: `zoom-mf3k9a2c4e`. */
export function spanId(
  prefix: string,
  now = Date.now(),
  random: (bytes: Uint8Array) => void = (b) => crypto.getRandomValues(b),
): string {
  const bytes = new Uint8Array(2);
  random(bytes);
  const salt = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `${prefix}-${now.toString(36)}${salt}`;
}
