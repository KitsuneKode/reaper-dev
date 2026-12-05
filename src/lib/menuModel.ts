import type { LucideIcon } from "lucide-react";

/** One row of a context menu: an action, a submenu of actions, or a set of choices. */
export interface MenuAction {
  id: string;
  label: string;
  icon?: LucideIcon;
  /** The keys that do the same thing outside the menu, shown on the right. */
  keys?: readonly string[];
  /** Rows with the same group sit together; groups keep the order they first appear in. */
  group?: string;
  disabled?: boolean;
  /** Destructive rows always come last, in red. */
  destructive?: boolean;
  hidden?: boolean;
  onSelect?: () => void;
  /** A submenu. */
  children?: readonly MenuAction[];
  /** A submenu of choices, one of them checked. */
  choices?: MenuChoices;
  /** A row that toggles, shown with a check when on. */
  checked?: boolean;
}

export interface MenuChoices {
  value: string;
  options: readonly { value: string; label: string }[];
  onChoose: (value: string) => void;
}

export interface MenuSection {
  key: string;
  items: MenuAction[];
}

export interface MenuSpec {
  /** Says what the menu acts on ("Zoom 1.5×", "3 recordings"). */
  title?: string;
  items: readonly MenuAction[];
}

/**
 * The rows to show, in sections: hidden rows dropped, rows grouped in the order their group
 * first appears, every destructive row moved into one last section, and empty sections gone.
 */
export function arrangeMenu(items: readonly MenuAction[]): MenuSection[] {
  const sections = new Map<string, MenuAction[]>();
  const danger: MenuAction[] = [];
  for (const item of items) {
    if (item.hidden) continue;
    if (item.destructive) {
      danger.push(item);
      continue;
    }
    const key = item.group ?? "";
    const list = sections.get(key);
    if (list) list.push(item);
    else sections.set(key, [item]);
  }
  const out = [...sections].map(([key, list]) => ({ key, items: list }));
  if (danger.length > 0) out.push({ key: "danger", items: danger });
  return out.filter((s) => s.items.length > 0);
}

export function hasActions(spec: MenuSpec | null): spec is MenuSpec {
  return spec !== null && arrangeMenu(spec.items).length > 0;
}

const MOD = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform) ? "⌘" : "Ctrl";

/** Platform names for the keys a menu row shows. */
export const KEY = {
  mod: MOD,
  shift: "Shift",
  alt: "Alt",
  enter: "Enter",
  del: "Del",
  f2: "F2",
  esc: "Esc",
  space: "Space",
} as const;
