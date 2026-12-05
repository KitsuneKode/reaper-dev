import type { ReaperProject } from "./types";

/** A fresh project id: 16 hex digits, the same shape the engine gives a take. */
export function newProjectId(
  random: (bytes: Uint8Array) => void = (b) => crypto.getRandomValues(b),
): string {
  const bytes = new Uint8Array(8);
  random(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export const TITLE_MAX = 120;

/** The title to save from a rename field, or null when it is empty or unchanged. */
export function renamedTitle(value: string, current: string): string | null {
  const next = value.replaceAll(/\s+/g, " ").trim().slice(0, TITLE_MAX);
  return next && next !== current ? next : null;
}

/** "Demo copy", then "Demo copy 2", "Demo copy 3"… whichever no other project has. */
export function copyTitle(title: string, taken: ReadonlySet<string>): string {
  const base = (title.trim() || "Untitled").replace(/ copy(?: \d+)?$/, "");
  const first = `${base} copy`;
  if (!taken.has(first)) return first;
  for (let n = 2; ; n++) {
    const next = `${base} copy ${n}`;
    if (!taken.has(next)) return next;
  }
}

/**
 * A new project that points at the same media as `p`, with its own id, title and creation
 * time and no revision (the engine creates it). The engine counts references before it
 * deletes media, so deleting either one leaves the other playable.
 */
export function duplicateOf<T extends ReaperProject>(
  p: T,
  id: string,
  others: readonly ReaperProject[],
  now: Date = new Date(),
): T {
  const copy = structuredClone(p);
  copy.id = id;
  copy.title = copyTitle(p.title ?? "", new Set(others.map((o) => o.title)));
  copy.created_at = now.toISOString();
  delete copy.revision;
  return copy;
}
