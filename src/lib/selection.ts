/**
 * Selecting in a list, the same way everywhere: a plain click picks one, Ctrl (⌘) toggles
 * one in or out, Shift picks the run from the anchor (the last plain or toggled pick) to
 * the clicked item, and Ctrl+Shift adds that run to what is already picked.
 */
export interface ListSelection {
  ids: ReadonlySet<string>;
  anchor: string | null;
}

export const NO_SELECTION: ListSelection = { ids: new Set(), anchor: null };

export interface PickMods {
  toggle: boolean;
  range: boolean;
}

export function pickMods(e: { ctrlKey: boolean; metaKey: boolean; shiftKey: boolean }): PickMods {
  return { toggle: e.ctrlKey || e.metaKey, range: e.shiftKey };
}

/** Whether a click with these keys selects rather than opens. */
export function picksInsteadOfOpening(mods: PickMods): boolean {
  return mods.toggle || mods.range;
}

export function pick(
  sel: ListSelection,
  id: string,
  order: readonly string[],
  mods: PickMods,
): ListSelection {
  if (mods.range && sel.anchor !== null) {
    const a = order.indexOf(sel.anchor);
    const b = order.indexOf(id);
    if (a >= 0 && b >= 0) {
      const run = order.slice(Math.min(a, b), Math.max(a, b) + 1);
      const ids = new Set(mods.toggle ? [...sel.ids, ...run] : run);
      return { ids, anchor: sel.anchor };
    }
  }
  if (mods.toggle) {
    const ids = new Set(sel.ids);
    if (ids.has(id)) ids.delete(id);
    else ids.add(id);
    return { ids, anchor: id };
  }
  return { ids: new Set([id]), anchor: id };
}

export function pickAll(order: readonly string[]): ListSelection {
  return { ids: new Set(order), anchor: order[0] ?? null };
}

/** The selection with ids no longer in `order` dropped (deleted, filtered out). */
export function prune(sel: ListSelection, order: readonly string[]): ListSelection {
  const present = new Set(order);
  const kept = [...sel.ids].filter((id) => present.has(id));
  if (kept.length === sel.ids.size && (sel.anchor === null || present.has(sel.anchor))) return sel;
  return {
    ids: new Set(kept),
    anchor: sel.anchor !== null && present.has(sel.anchor) ? sel.anchor : null,
  };
}

/**
 * What a command (Delete, a menu row) acts on when `id` is the item it was aimed at: the
 * whole selection when `id` is part of it, else `id` alone.
 */
export function targetsOf(sel: ListSelection, id: string, order: readonly string[]): string[] {
  if (!sel.ids.has(id)) return [id];
  return order.filter((o) => sel.ids.has(o));
}
