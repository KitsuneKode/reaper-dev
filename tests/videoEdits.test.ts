import { describe, expect, test } from "bun:test";
import {
  applyVideoPatch,
  bubbleGrabOffset,
  bubblePositionAt,
  cutsWithPauseAt,
  cutsWithSegmentAt,
  uniqueCuts,
  updateCutRangeIn,
  initialPlayheadFrom,
  fieldsKey,
  insertZoom,
  resetTrim,
  retimeCue,
  shouldCoalesce,
  shouldForgetPlayhead,
  trimAtPlayhead,
  trimEdgeAt,
  zoomAtPlayhead,
  zoomFocusAt,
} from "../src/editor/video/projectEdits";
import { createDemoVideoProject } from "../src/lib/presets";
import type { VideoTrimRange } from "../src/lib/types";

const trim = (over: Partial<VideoTrimRange> = {}): VideoTrimRange => ({
  start_ms: 0,
  end_ms: 10_000,
  cuts: [],
  speed: 1,
  ...over,
});

const geo = {
  outW: 1000,
  outH: 600,
  pad: 100,
  frameX: 100,
  frameY: 100,
  frameW: 800,
  frameH: 400,
  barH: 0,
};

describe("video patches", () => {
  test("changing the edit drops a stale mastered mix", () => {
    const base = { ...createDemoVideoProject(), preview_audio_path: "/m/mix.wav" };
    const sameEdit = applyVideoPatch(base, { trim: { ...base.trim } });
    expect(sameEdit.preview_audio_path).toBe("/m/mix.wav");
    const recut = applyVideoPatch(base, { trim: { ...base.trim, cuts: [[1000, 2000]] } });
    expect(recut.preview_audio_path).toBeNull();
    const faster = applyVideoPatch(base, { trim: { ...base.trim, speed: 2 } });
    expect(faster.preview_audio_path).toBeNull();
    const ramped = applyVideoPatch(base, {
      trim: { ...base.trim, speed_ramps: [{ id: "r", start_ms: 0, end_ms: 900, speed: 2 }] },
    });
    expect(ramped.preview_audio_path).toBeNull();
    const titled = applyVideoPatch(base, { title: "New" });
    expect(titled.preview_audio_path).toBe("/m/mix.wav");
    expect(titled.title).toBe("New");
  });
});

describe("zooms and cuts at the playhead", () => {
  test("zoom is clamped to the trim and refused near the end", () => {
    const z = zoomAtPlayhead(9000, trim(), "z1");
    expect(z).toMatchObject({ start_ms: 9000, end_ms: 10_000, scale: 1.6, auto: false });
    expect(zoomAtPlayhead(9500, trim(), "z2")).toBeNull();
    expect(zoomAtPlayhead(-50, trim({ start_ms: 500 }), "z3")?.start_ms).toBe(500);
  });

  test("zooms stay sorted", () => {
    const a = zoomAtPlayhead(5000, trim(), "a");
    const b = zoomAtPlayhead(1000, trim(), "b");
    if (!a || !b) throw new Error("expected zooms");
    expect(insertZoom([a], b).map((z) => z.id)).toEqual(["b", "a"]);
  });

  test("pause cuts are sorted and refused at the very end", () => {
    expect(cutsWithPauseAt(trim({ cuts: [[5000, 5600]] }), 1000)).toEqual([
      [1000, 1600],
      [5000, 5600],
    ]);
    expect(cutsWithPauseAt(trim(), 9900)).toBeNull();
    expect(cutsWithPauseAt(trim(), 9500)).toEqual([[9500, 10_000]]);
  });

  test("a second pause cut at the same spot is refused", () => {
    expect(cutsWithPauseAt(trim({ cuts: [[1000, 1600]] }), 1000)).toBeNull();
  });

  test("segment cuts default to 2s, shift backward near the end, and resize cleanly", () => {
    expect(cutsWithSegmentAt(trim(), 2000)).toEqual([[2000, 4000]]);
    expect(cutsWithSegmentAt(trim(), 9900)).toEqual([[8000, 10_000]]);
    expect(updateCutRangeIn(trim({ cuts: [[2000, 4000]] }), 0, 1500, 6200)).toEqual([
      [1500, 6200],
    ]);
  });

  test("identical cuts collapse to one", () => {
    expect(
      uniqueCuts([
        [5000, 5600],
        [1000, 1600],
        [5000, 5600],
        [5000, 5400],
      ]),
    ).toEqual([
      [1000, 1600],
      [5000, 5400],
      [5000, 5600],
    ]);
  });
});

describe("trim edits", () => {
  test("in and out points keep a minimum clip", () => {
    expect(trimAtPlayhead("in", 2000, trim())?.start_ms).toBe(2000);
    expect(trimAtPlayhead("in", 9800, trim())).toBeNull();
    expect(trimAtPlayhead("out", 8000, trim())?.end_ms).toBe(8000);
    expect(trimAtPlayhead("out", 200, trim())).toBeNull();
  });

  test("dragged edges clamp and report no-ops as null", () => {
    expect(trimEdgeAt("start", -500, trim({ start_ms: 100 }), 10_000)?.start_ms).toBe(0);
    expect(trimEdgeAt("start", 0, trim(), 10_000)).toBeNull();
    expect(trimEdgeAt("start", 9900, trim(), 10_000)?.start_ms).toBe(9600);
    expect(trimEdgeAt("end", 20_000, trim({ end_ms: 9000 }), 10_000)?.end_ms).toBe(10_000);
    expect(trimEdgeAt("end", 0, trim({ start_ms: 1000 }), 10_000)?.end_ms).toBe(1400);
  });

  test("reset restores the whole clip", () => {
    expect(resetTrim(trim({ start_ms: 5, end_ms: 6, cuts: [[1, 2]], speed: 2 }), 9000)).toEqual({
      start_ms: 0,
      end_ms: 9000,
      cuts: [],
      speed: 2,
    });
  });
});

describe("stage pointer maths", () => {
  test("zoom focus is normalised to the frame and clamped", () => {
    expect(zoomFocusAt(500, 300, geo)).toEqual({ target_x: 0.5, target_y: 0.5 });
    expect(zoomFocusAt(0, 9999, geo)).toEqual({ target_x: 0, target_y: 1 });
  });

  test("bubble grab only inside the bubble", () => {
    const rect = { x: 100, y: 100, size: 50 };
    expect(bubbleGrabOffset(null, 0, 0)).toBeNull();
    expect(bubbleGrabOffset(rect, 90, 120)).toBeNull();
    expect(bubbleGrabOffset(rect, 130, 120)).toEqual({ dx: 5, dy: -5 });
  });

  test("bubble position stays on screen", () => {
    expect(bubblePositionAt(500, 300, { dx: 0, dy: 0 }, geo)).toEqual({ x: 0.5, y: 0.5 });
    expect(bubblePositionAt(-100, 5000, { dx: 0, dy: 0 }, geo)).toEqual({ x: 0.05, y: 0.95 });
  });
});

describe("playhead memory", () => {
  test("restores a stored playhead inside the trim", () => {
    expect(initialPlayheadFrom("4200", trim(), false)).toBe(4200);
    expect(initialPlayheadFrom("not a number", trim({ start_ms: 300 }), false)).toBe(300);
    expect(initialPlayheadFrom("12000", trim(), false)).toBe(0);
    expect(initialPlayheadFrom(null, trim(), true)).toBe(1200);
    expect(initialPlayheadFrom(null, trim({ end_ms: 800 }), true)).toBe(800);
  });

  test("forgets near the start and the end", () => {
    expect(shouldForgetPlayhead(100, 10_000)).toBe(true);
    expect(shouldForgetPlayhead(9700, 10_000)).toBe(true);
    expect(shouldForgetPlayhead(5000, 10_000)).toBe(false);
  });
});

describe("undo coalescing", () => {
  test("only repeated edits to the same control merge", () => {
    expect(fieldsKey("frame", { padding: 1, radius: 2 })).toBe("frame:padding,radius");
    expect(shouldCoalesce("frame:padding", "frame:padding", 100, 600)).toBe(true);
    expect(shouldCoalesce("frame:padding", "frame:padding", 700, 600)).toBe(false);
    expect(shouldCoalesce("frame:padding", "frame:radius", 50, 600)).toBe(false);
    expect(shouldCoalesce(undefined, "title", 10, 600)).toBe(false);
  });

  test("adding, deleting and cutting never merge, even back to back", () => {
    expect(shouldCoalesce(undefined, undefined, 0, 600)).toBe(false);
    expect(shouldCoalesce("zoom:a:range", undefined, 0, 600)).toBe(false);
    expect(shouldCoalesce("zoom:a:range", "zoom:b:range", 0, 600)).toBe(false);
  });
});

describe("caption retiming", () => {
  const cue = {
    id: "c",
    start_ms: 1_000,
    end_ms: 3_000,
    text: "one two",
    words: [
      { word: "one", start_ms: 1_000, end_ms: 1_400 },
      { word: "two", start_ms: 2_200, end_ms: 3_000 },
    ],
  };

  test("moving a cue shifts its transcribed word timing intact", () => {
    const moved = retimeCue(cue, 5_000, 7_000);
    expect(moved.words).toEqual([
      { word: "one", start_ms: 5_000, end_ms: 5_400 },
      { word: "two", start_ms: 6_200, end_ms: 7_000 },
    ]);
  });

  test("resizing scales word timing and keeps words inside the cue", () => {
    const shrunk = retimeCue(cue, 1_000, 2_000);
    expect(shrunk.words).toEqual([
      { word: "one", start_ms: 1_000, end_ms: 1_200 },
      { word: "two", start_ms: 1_600, end_ms: 2_000 },
    ]);
    expect(retimeCue({ ...cue, words: [] }, 0, 500).words).toEqual([]);
  });
});
