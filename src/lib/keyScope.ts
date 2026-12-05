import { isTyping } from "./dom";

const SHOWN = ":not([data-closed]):not([data-ending-style]):not([hidden])";

const OVERLAYS = [
  `[role="dialog"]${SHOWN}`,
  `[role="alertdialog"]${SHOWN}`,
  `[role="menu"]${SHOWN}`,
  `[role="listbox"][data-open]${SHOWN}`,
  "[data-key-owner]",
].join(", ");

const CONTROLS =
  'button, a[href], summary, input, select, textarea, [role="button"], [role="switch"], [role="checkbox"], [role="radio"], [role="menuitem"], [role="option"], [role="tab"], [role="slider"], [contenteditable="true"]';

export function overlayOwnsKeys(root: ParentNode = document): boolean {
  return root.querySelector(OVERLAYS) !== null;
}

export function shortcutMayAct(e: KeyboardEvent): boolean {
  if (e.defaultPrevented || e.isComposing) return false;
  if (isTyping(e.target)) return false;
  return !overlayOwnsKeys();
}

export function spacePlays(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el?.closest || el === document.body || el === document.documentElement) return true;
  if (el.closest(CONTROLS)) return false;
  return el.closest("[data-space-plays]") !== null;
}

const SCOPE = "[data-key-scope]";

/** The part of the app `target` sits in (`library`, `timeline`, `stage`, `inspector`…), if any. */
export function scopeOf(target: EventTarget | null): string | null {
  const el = target as HTMLElement | null;
  return el?.closest?.<HTMLElement>(SCOPE)?.dataset.keyScope ?? null;
}

function atRoot(el: HTMLElement | null): boolean {
  return !el || el === document.body || el === document.documentElement;
}

/**
 * Whether an editing key (Delete, Duplicate) pressed with focus on `target` may act on a
 * selection that lives in one of `owners`. Focus on the page, or on a control that belongs
 * to no panel (a header button), counts for every scope; focus in another panel (the
 * inspector, the library) never does, so Delete never deletes from the wrong panel.
 */
export function scopeMayEdit(target: EventTarget | null, owners: readonly string[]): boolean {
  const el = target as HTMLElement | null;
  if (atRoot(el)) return true;
  if (isTyping(el)) return false;
  const scope = scopeOf(el);
  return scope === null || owners.includes(scope);
}

/**
 * Esc, one step out: from a control to the region it sits in, from a region to the region
 * around it, and from the outermost region back to the page. Returns false when focus is
 * already on the page, so the caller can do its own last step.
 */
export function stepOut(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (atRoot(el) || !el?.closest) return false;
  const region = el.closest<HTMLElement>(SCOPE);
  if (region && region !== el) return focusRegion(region);
  const outer = region?.parentElement?.closest<HTMLElement>(SCOPE);
  if (outer) return focusRegion(outer);
  el.blur();
  return true;
}

/**
 * Focuses a region that isn't normally focusable, for as long as focus stays on it, so a
 * click on its empty space never steals focus from the page.
 */
function focusRegion(region: HTMLElement): boolean {
  if (!region.hasAttribute("tabindex")) {
    region.setAttribute("tabindex", "-1");
    region.addEventListener("blur", () => region.removeAttribute("tabindex"), { once: true });
  }
  region.focus({ preventScroll: true });
  return document.activeElement === region;
}
