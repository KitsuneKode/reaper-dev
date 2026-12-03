import { describe, expect, test } from "bun:test";
import { formatPrepPhase } from "../src/hooks/useMediaPrep";
import { bayerStepForPercent } from "../src/lib/dither";

describe("dithered media preparation helpers", () => {
  test("maps progress percentages monotonically across 16 Bayer steps", () => {
    expect(bayerStepForPercent(-10)).toBe(0);
    expect(bayerStepForPercent(0)).toBe(0);
    expect(bayerStepForPercent(50)).toBe(8);
    expect(bayerStepForPercent(100)).toBe(16);
    expect(bayerStepForPercent(140)).toBe(16);
    for (let p = 0; p < 100; p++) {
      expect(bayerStepForPercent(p + 1)).toBeGreaterThanOrEqual(bayerStepForPercent(p));
    }
  });

  test("formats post-capture phase labels cleanly", () => {
    expect(formatPrepPhase("poster")).toBe("Capturing preview");
    expect(formatPrepPhase("peaks")).toBe("Analyzing audio");
    expect(formatPrepPhase("proxy")).toBe("Preparing preview");
    expect(formatPrepPhase("tracks")).toBe("Syncing displays");
    expect(formatPrepPhase("ready")).toBe("Ready");
  });
});
