import { describe, expect, test } from "bun:test";
import { COMMANDS } from "../src/editor/video/useVideoKeyboard";
import { KEYMAP } from "../src/lib/keymap";

const KEY_NAMES: Record<string, string> = { BracketLeft: "[", BracketRight: "]" };

describe("the shortcuts sheet", () => {
  test("lists every key the video editor answers to", () => {
    const listed = new Set(KEYMAP.flatMap((s) => s.items.flatMap((i) => i.keys)));
    const missing = Object.keys(COMMANDS)
      .map((code) => KEY_NAMES[code] ?? code.replace(/^Key/, ""))
      .filter((key) => !listed.has(key));
    expect(missing).toEqual([]);
  });

  test("V records a voice-over", () => {
    const editing = KEYMAP.find((s) => s.title === "Editing");
    expect(editing?.items.find((i) => i.keys.join() === "V")?.label).toMatch(/voice-over/);
  });
});
