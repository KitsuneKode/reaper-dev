import { Kbd, KbdGroup } from "@/components/ui/kbd";
import { SettingsCard, SettingsPageHead } from "./settingsTypes";

interface ShortcutGroup {
  title: string;
  items: [string, string[]][];
}

const GROUPS: ShortcutGroup[] = [
  {
    title: "Navigation & Library",
    items: [
      ["Command menu", ["Ctrl", "K"]],
      ["Search library", ["/"]],
      ["Open settings", ["Ctrl", ","]],
      ["Rename selected item", ["F2"]],
      ["Duplicate selected item", ["Ctrl", "D"]],
      ["Copy image or file", ["Ctrl", "C"]],
      ["Copy OCR text from screenshot", ["Ctrl", "Shift", "C"]],
    ],
  },
  {
    title: "Playback & Scrubbing",
    items: [
      ["Play / pause", ["Space"]],
      ["Play at 2×", ["Hold Space"]],
      ["Step one frame", ["←", "→"]],
      ["Skip one second", ["Shift", "←"]],
      ["Shuttle back / pause / forward", ["J", "K", "L"]],
    ],
  },
  {
    title: "Timeline & Editing",
    items: [
      ["Zoom the timeline", ["Ctrl", "Scroll"]],
      ["Add zoom keyframe", ["Z"]],
      ["Cut at playhead", ["S"]],
      ["Set in / out points", ["I", "O"]],
      ["Undo / Redo", ["Ctrl", "Z"]],
    ],
  },
];

export function ShortcutsSettingsPage() {
  return (
    <div className="settings-stack">
      <SettingsPageHead
        title="Shortcuts"
        accent="Keyboard"
        description="Built to keep your hands on the keyboard from capture through final export."
      />

      {GROUPS.map((group) => (
        <SettingsCard key={group.title} title={group.title}>
          {group.items.map(([label, keys]) => (
            <div key={label} className="row">
              <span>{label}</span>
              <KbdGroup>
                {keys.map((k) => (
                  <Kbd key={k}>{k}</Kbd>
                ))}
              </KbdGroup>
            </div>
          ))}
        </SettingsCard>
      ))}
    </div>
  );
}
