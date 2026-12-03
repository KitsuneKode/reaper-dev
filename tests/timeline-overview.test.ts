import { describe, expect, test } from "bun:test";
import {
  activeMasksAt,
  buildOverviewWavePath,
  clampMaskRect,
  computeViewportWindow,
  DEFAULT_MASK_DURATION_MS,
  defaultMaskAt,
  editLoopRange,
  MIN_MASK_SIZE,
  moveMaskRect,
  nextMaskStyle,
  nudgeMaskTiming,
  resizeMaskRect,
  scrollLeftFromOverviewClick,
} from "../src/editor/video/timelineOverview.ts";
import type { VideoMask } from "../src/lib/types";

const sampleMask = (over: Partial<VideoMask> = {}): VideoMask => ({
  id: "mask-1",
  start_ms: 1000,
  end_ms: 4000,
  x: 0.25,
  y: 0.25,
  w: 0.3,
  h: 0.2,
  kind: "mask",
  style: "blur",
  ...over,
});

describe("computeViewportWindow", () => {
  test("returns full width when content fits inside viewport", () => {
    expect(computeViewportWindow(0, 800, 800)).toEqual({ leftPct: 0, widthPct: 100 });
    expect(computeViewportWindow(120, 900, 600)).toEqual({ leftPct: 0, widthPct: 100 });
  });

  test("handles zero, negative, or non-finite dimensions safely", () => {
    expect(computeViewportWindow(0, 0, 1000)).toEqual({ leftPct: 0, widthPct: 100 });
    expect(computeViewportWindow(0, 500, 0)).toEqual({ leftPct: 0, widthPct: 100 });
    expect(computeViewportWindow(Number.NaN, 500, 1000)).toEqual({ leftPct: 0, widthPct: 50 });
  });

  test("computes accurate percentages and clamps scroll bounds", () => {
    expect(computeViewportWindow(0, 250, 1000)).toEqual({ leftPct: 0, widthPct: 25 });
    expect(computeViewportWindow(250, 250, 1000)).toEqual({ leftPct: 25, widthPct: 25 });
    expect(computeViewportWindow(750, 250, 1000)).toEqual({ leftPct: 75, widthPct: 25 });
    expect(computeViewportWindow(-100, 250, 1000)).toEqual({ leftPct: 0, widthPct: 25 });
    expect(computeViewportWindow(9999, 250, 1000)).toEqual({ leftPct: 75, widthPct: 25 });
  });
});

describe("scrollLeftFromOverviewClick", () => {
  test("centers viewport around click ratio", () => {
    expect(scrollLeftFromOverviewClick(0.5, 200, 1000)).toBe(400);
    expect(scrollLeftFromOverviewClick(0.3, 200, 1000)).toBe(200);
  });

  test("clamps cleanly to [0, maxScroll]", () => {
    expect(scrollLeftFromOverviewClick(0, 200, 1000)).toBe(0);
    expect(scrollLeftFromOverviewClick(0.05, 200, 1000)).toBe(0);
    expect(scrollLeftFromOverviewClick(0.95, 200, 1000)).toBe(800);
    expect(scrollLeftFromOverviewClick(1.5, 200, 1000)).toBe(800);
    expect(scrollLeftFromOverviewClick(-0.2, 200, 1000)).toBe(0);
  });

  test("returns 0 when unzoomed or invalid", () => {
    expect(scrollLeftFromOverviewClick(0.5, 800, 800)).toBe(0);
    expect(scrollLeftFromOverviewClick(0.5, 900, 600)).toBe(0);
    expect(scrollLeftFromOverviewClick(Number.NaN, 200, 1000)).toBe(0);
  });
});

describe("editLoopRange", () => {
  test("returns symmetric window around center with default 1500ms radius", () => {
    expect(editLoopRange(5000, 12_000)).toEqual([3500, 6500]);
    expect(editLoopRange(5000, 12_000, 800)).toEqual([4200, 5800]);
  });

  test("clamps cleanly at timeline start and end", () => {
    expect(editLoopRange(500, 10_000)).toEqual([0, 2000]);
    expect(editLoopRange(9500, 10_000)).toEqual([8000, 10_000]);
    expect(editLoopRange(500, 1000)).toEqual([0, 1000]);
  });

  test("handles zero duration and out-of-range centers", () => {
    expect(editLoopRange(500, 0)).toEqual([0, 0]);
    expect(editLoopRange(-1000, 10_000)).toEqual([0, 1500]);
    expect(editLoopRange(50_000, 10_000)).toEqual([8500, 10_000]);
  });
});

describe("clampMaskRect", () => {
  test("preserves valid normalized rect", () => {
    expect(clampMaskRect({ x: 0.2, y: 0.3, w: 0.4, h: 0.25 })).toEqual({
      x: 0.2,
      y: 0.3,
      w: 0.4,
      h: 0.25,
    });
  });

  test("enforces minimum 0.04 size and keeps box within [0..1]", () => {
    expect(clampMaskRect({ x: 0.5, y: 0.5, w: 0.001, h: -2 })).toEqual({
      x: 0.5,
      y: 0.5,
      w: MIN_MASK_SIZE,
      h: MIN_MASK_SIZE,
    });
    const clamped = clampMaskRect({ x: 0.9, y: 0.95, w: 0.3, h: 0.2 });
    expect(clamped.w).toBe(0.3);
    expect(clamped.h).toBe(0.2);
    expect(clamped.x).toBeCloseTo(0.7, 6);
    expect(clamped.y).toBeCloseTo(0.8, 6);
  });

  test("clamps oversized dimensions and negative coordinates", () => {
    expect(clampMaskRect({ x: -0.5, y: -0.2, w: 2, h: 1.5 })).toEqual({
      x: 0,
      y: 0,
      w: 1,
      h: 1,
    });
  });
});

describe("defaultMaskAt", () => {
  test("creates centered privacy mask lasting 3s by default", () => {
    const m = defaultMaskAt(2000, 10_000);
    expect(m.kind).toBe("mask");
    expect(m.style).toBe("blur");
    expect(m.start_ms).toBe(2000);
    expect(m.end_ms).toBe(2000 + DEFAULT_MASK_DURATION_MS);
    expect(m.x + m.w / 2).toBeCloseTo(0.5, 6);
    expect(m.y + m.h / 2).toBeCloseTo(0.5, 6);
    expect(m.id.startsWith("mask-")).toBe(true);
  });

  test("creates centered highlight and clamps to durationMs near the end", () => {
    const h = defaultMaskAt(8500, 10_000, "highlight");
    expect(h.kind).toBe("highlight");
    expect(h.start_ms).toBe(8500);
    expect(h.end_ms).toBe(10_000);
    expect(h.x + h.w / 2).toBeCloseTo(0.5, 6);
    expect(h.y + h.h / 2).toBeCloseTo(0.5, 6);
  });

  test("pulls start back when invoked at the very end of a non-empty clip", () => {
    const atEnd = defaultMaskAt(10_000, 10_000);
    expect(atEnd.start_ms).toBe(7000);
    expect(atEnd.end_ms).toBe(10_000);
  });
});

describe("activeMasksAt", () => {
  const masks = [
    sampleMask({ id: "a", start_ms: 1000, end_ms: 3000 }),
    sampleMask({ id: "b", start_ms: 2500, end_ms: 5000 }),
    sampleMask({ id: "c", start_ms: 6000, end_ms: 7000 }),
  ];

  test("handles undefined and empty lists", () => {
    expect(activeMasksAt(undefined, 1000)).toEqual([]);
    expect(activeMasksAt([], 1000)).toEqual([]);
  });

  test("matches inclusive boundaries and overlapping ranges", () => {
    expect(activeMasksAt(masks, 999).map((m) => m.id)).toEqual([]);
    expect(activeMasksAt(masks, 1000).map((m) => m.id)).toEqual(["a"]);
    expect(activeMasksAt(masks, 2750).map((m) => m.id)).toEqual(["a", "b"]);
    expect(activeMasksAt(masks, 3000).map((m) => m.id)).toEqual(["a", "b"]);
    expect(activeMasksAt(masks, 5000).map((m) => m.id)).toEqual(["b"]);
    expect(activeMasksAt(masks, 5500).map((m) => m.id)).toEqual([]);
  });
});

describe("mask manipulation & waveform helpers", () => {
  test("moveMaskRect preserves dimensions while clamping inside frame", () => {
    const moved = moveMaskRect({ x: 0.7, y: 0.7, w: 0.2, h: 0.2 }, 0.5, -0.9);
    expect(moved.w).toBe(0.2);
    expect(moved.h).toBe(0.2);
    expect(moved.x).toBeCloseTo(0.8, 6);
    expect(moved.y).toBe(0);
  });

  test("resizeMaskRect anchors opposite corner and respects minimum size", () => {
    const se = resizeMaskRect({ x: 0.2, y: 0.2, w: 0.3, h: 0.3 }, "se", 0.2, -0.5);
    expect(se.x).toBeCloseTo(0.2, 6);
    expect(se.y).toBeCloseTo(0.2, 6);
    expect(se.w).toBeCloseTo(0.5, 6);
    expect(se.h).toBeCloseTo(MIN_MASK_SIZE, 6);

    const nw = resizeMaskRect({ x: 0.2, y: 0.2, w: 0.3, h: 0.3 }, "nw", -0.1, 0.4);
    expect(nw.x).toBeCloseTo(0.1, 6);
    expect(nw.x + nw.w).toBeCloseTo(0.5, 6);
    expect(nw.y + nw.h).toBeCloseTo(0.5, 6);
    expect(nw.h).toBeCloseTo(MIN_MASK_SIZE, 6);
  });

  test("nextMaskStyle cycles cleanly", () => {
    expect(nextMaskStyle("blur")).toBe("pixelate");
    expect(nextMaskStyle("pixelate")).toBe("solid");
    expect(nextMaskStyle("solid")).toBe("blur");
  });

  test("nudgeMaskTiming keeps start and end ordered inside clip bounds", () => {
    expect(nudgeMaskTiming({ start_ms: 1000, end_ms: 3000 }, "start_ms", -2000, 10_000)).toEqual({
      start_ms: 0,
      end_ms: 3000,
    });
    expect(nudgeMaskTiming({ start_ms: 1000, end_ms: 3000 }, "start_ms", 5000, 10_000)).toEqual({
      start_ms: 2750,
      end_ms: 3000,
    });
    expect(nudgeMaskTiming({ start_ms: 1000, end_ms: 3000 }, "end_ms", 9000, 10_000)).toEqual({
      start_ms: 1000,
      end_ms: 10_000,
    });
  });

  test("buildOverviewWavePath downsamples peaks into SVG path", () => {
    expect(buildOverviewWavePath(null)).toBeNull();
    expect(buildOverviewWavePath([])).toBeNull();
    const path = buildOverviewWavePath([0.2, 0.8, 0.5, 1], 16, 160, 20);
    expect(path).not.toBeNull();
    expect(path?.match(/M/g)?.length).toBe(16);
  });
});
