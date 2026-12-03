import { TOOLS } from "../editor/screenshot/constants";

export interface Shortcut {
  keys: string[];
  label: string;
}

export interface ShortcutSection {
  title: string;
  items: Shortcut[];
}

const MOD = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform) ? "⌘" : "Ctrl";

export const KEYMAP: ShortcutSection[] = [
  {
    title: "Everywhere",
    items: [
      { keys: [MOD, "K"], label: "Command menu" },
      { keys: ["?"], label: "Keyboard shortcuts" },
      { keys: ["/"], label: "Search the library" },
      { keys: [MOD, "B"], label: "Show or hide the sidebar" },
    ],
  },
  {
    title: "Playback",
    items: [
      { keys: ["Space"], label: "Play or pause" },
      { keys: ["J", "K", "L"], label: "Shuttle back, pause, forward" },
      { keys: ["←", "→"], label: "Seek; hold to seek faster" },
      { keys: ["↑", "↓"], label: "Volume" },
      { keys: ["M"], label: "Mute" },
      { keys: ["F"], label: "Full screen" },
      { keys: ["Shift", "I"], label: "Picture in picture" },
    ],
  },
  {
    title: "Editing",
    items: [
      { keys: ["I"], label: "Trim in at the playhead" },
      { keys: ["O"], label: "Trim out at the playhead" },
      { keys: ["S"], label: "Cut a pause at the playhead" },
      { keys: ["Z"], label: "Add a zoom at the playhead" },
      { keys: ["R"], label: "Add a speed ramp at the playhead" },
      { keys: ["C"], label: "Add a caption at the playhead" },
      { keys: ["V"], label: "Record a voice-over; press again to stop" },
      { keys: ["[", "]"], label: "Jump to the previous or next mark" },
      { keys: ["Delete"], label: "Delete the selected zoom" },
      { keys: [MOD, "Z"], label: "Undo" },
      { keys: [MOD, "Shift", "Z"], label: "Redo" },
      { keys: ["Esc"], label: "Deselect, or cancel a voice-over" },
    ],
  },
  {
    title: "A focused zoom, ramp, caption or camera range",
    items: [
      { keys: ["←", "→"], label: "Move by 0.1 s" },
      { keys: ["Shift", "←"], label: "Move by 1 s" },
      { keys: [MOD, "←"], label: "Move the start earlier or later" },
      { keys: ["Alt", "→"], label: "Move the end earlier or later" },
      { keys: ["Enter"], label: "Open a zoom's settings or cycle a ramp's speed" },
    ],
  },
  {
    title: "Screenshot editor",
    items: [
      ...TOOLS.map((t) => ({ keys: [t.key], label: t.label })),
      { keys: ["Delete"], label: "Delete the selected mark" },
      { keys: [MOD, "Z"], label: "Undo" },
      { keys: [MOD, "Y"], label: "Redo" },
    ],
  },
];

export function isShortcutsKey(
  e: Pick<KeyboardEvent, "key" | "ctrlKey" | "metaKey" | "altKey">,
  typing: boolean,
): boolean {
  return e.key === "?" && !e.ctrlKey && !e.metaKey && !e.altKey && !typing;
}
