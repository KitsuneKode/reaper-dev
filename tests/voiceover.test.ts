import { describe, expect, test } from "bun:test";
import { outputToSourceMs, sourceToOutputMs } from "../src/lib/spring";
import type { VideoTrimRange, VoiceOverClip } from "../src/lib/types";
import {
  activeTakes,
  audition,
  chooseTake,
  gainLabel,
  levelFromSamples,
  migrateTake,
  migrateTakes,
  removeTake,
  setTakeGain,
  setTakeTrim,
  takeLabel,
  takeLanes,
  takeLength,
  takeSpan,
  takesInGroup,
  trimTakeEdge,
  voiceOverCursor,
  withTake,
} from "../src/editor/video/voiceover";

function trim(over: Partial<VideoTrimRange> = {}): VideoTrimRange {
  return { start_ms: 0, end_ms: 20_000, cuts: [], speed: 1, ...over };
}

const take = (over: Partial<VoiceOverClip> = {}): VoiceOverClip => ({
  id: "vo-1",
  path: "/m/a.webm",
  start_ms: 2000,
  duration_ms: 2000,
  gain: 1,
  anchor: "output",
  ...over,
});

describe("source ↔ output time", () => {
  test("cuts drop out of the output clock and map back to the next kept frame", () => {
    const t = trim({ cuts: [[1000, 1500]] });
    expect(sourceToOutputMs(900, t)).toBe(900);
    expect(sourceToOutputMs(1200, t)).toBe(1000);
    expect(sourceToOutputMs(2000, t)).toBe(1500);
    expect(outputToSourceMs(1000, t)).toBe(1500);
    expect(outputToSourceMs(1500, t)).toBe(2000);
  });

  test("global speed divides source time", () => {
    const t = trim({ speed: 2 });
    expect(sourceToOutputMs(4000, t)).toBe(2000);
    expect(outputToSourceMs(2000, t)).toBe(4000);
  });

  test("a ramp only stretches its own span", () => {
    const t = trim({ speed_ramps: [{ id: "r", start_ms: 0, end_ms: 1000, speed: 2 }] });
    expect(sourceToOutputMs(1000, t)).toBe(500);
    expect(sourceToOutputMs(2000, t)).toBe(1500);
    expect(outputToSourceMs(250, t)).toBe(500);
    expect(outputToSourceMs(1500, t)).toBe(2000);
  });

  test("round trips through cuts, speed and ramps", () => {
    const t = trim({
      cuts: [
        [3000, 3600],
        [9000, 9050],
      ],
      speed: 1.5,
      speed_ramps: [{ id: "r", start_ms: 5000, end_ms: 7000, speed: 4 }],
    });
    for (const src of [0, 1234, 2999, 3600, 4999, 5000, 6500, 8000, 12_000]) {
      expect(outputToSourceMs(sourceToOutputMs(src, t), t)).toBeCloseTo(src, 6);
    }
    expect(outputToSourceMs(1e9, t)).toBe(20_000);
  });
});

describe("take timing", () => {
  test("at 2× a 2 s take still plays 2 s of output, from its mapped start", () => {
    const t = trim({ speed: 2 });
    const c = take();
    expect(takeSpan(c, t)).toEqual({ outStart: 1000, outEnd: 3000, srcStart: 2000, srcEnd: 6000 });
    expect(voiceOverCursor(c, 999, t)).toBeNull();
    expect(voiceOverCursor(c, 1000, t)).toBe(0);
    expect(voiceOverCursor(c, 1500, t)).toBe(0.5);
    expect(voiceOverCursor(c, 2999, t)).toBeCloseTo(1.999, 6);
    expect(voiceOverCursor(c, 3000, t)).toBeNull();
  });

  test("a cut inside the take's source span does not shorten it", () => {
    const t = trim({ cuts: [[2500, 3000]] });
    const span = takeSpan(take(), t);
    expect(span.outEnd - span.outStart).toBe(2000);
    expect(span.srcEnd).toBe(4500);
    expect(voiceOverCursor(take(), 3900, t)).toBeCloseTo(1.9, 6);
  });

  test("a ramp before the take moves its start", () => {
    const t = trim({ speed_ramps: [{ id: "r", start_ms: 0, end_ms: 1000, speed: 2 }] });
    expect(takeSpan(take(), t).outStart).toBe(1500);
    expect(voiceOverCursor(take(), 1500, t)).toBe(0);
  });

  test("in/out trim plays only the kept part of the file", () => {
    const c = take({ duration_ms: 3000, in_ms: 500, out_ms: 2500 });
    expect(takeLength(c)).toBe(2000);
    expect(voiceOverCursor(c, 2000, trim())).toBe(0.5);
    expect(voiceOverCursor(c, 4000, trim())).toBeNull();
    expect(takeLength(take({ out_ms: 99_000 }))).toBe(2000);
  });

  test("lanes stack takes that overlap on the output clock", () => {
    const t = trim({ speed: 2 });
    const lanes = takeLanes([take({ id: "a", start_ms: 0 }), take({ id: "b", start_ms: 3000 })], t);
    expect([...lanes.values()]).toEqual([0, 1]);
    const apart = takeLanes([take({ id: "a", start_ms: 0 }), take({ id: "b", start_ms: 4000 })], t);
    expect([...apart.values()]).toEqual([0, 0]);
  });
});

describe("migration", () => {
  test("legacy takes become real-time takes on the output clock", () => {
    const legacy = { id: "old", path: "/m/o.webm", start_ms: 1000, duration_ms: 4000, gain: 1 };
    const t = trim({ speed: 2 });
    const migrated = migrateTake(legacy, t);
    expect(migrated).toEqual({ ...legacy, anchor: "output", duration_ms: 2000 });
    expect(migrateTake(migrated, t)).toBe(migrated);
    expect(activeTakes([migrated])).toHaveLength(1);
  });

  test("an already migrated list is returned as is", () => {
    const list = [take()];
    expect(migrateTakes(list, trim())).toBe(list);
    expect(migrateTakes(undefined, trim())).toEqual([]);
  });
});

describe("retakes", () => {
  const first = take({ id: "a", start_ms: 1000 });
  const later = take({ id: "b", start_ms: 8000, duration_ms: 1000 });

  test("a take over an earlier one becomes active and keeps the earlier as an alternate", () => {
    const r = withTake(
      [first, later],
      { id: "c", path: "/m/c.webm", start_ms: 2500, duration_ms: 1000 },
      trim(),
    );
    expect(r.replaced).toBe(1);
    expect(r.clips.map((c) => c.id)).toEqual(["a", "c", "b"]);
    expect(activeTakes(r.clips).map((c) => c.id)).toEqual(["c", "b"]);
    expect(takesInGroup(r.clips, "c").map((c) => [c.id, c.take, c.active])).toEqual([
      ["a", 1, false],
      ["c", 2, true],
    ]);
  });

  test("switching back activates one take of the group", () => {
    const { clips } = withTake(
      [first],
      { id: "c", path: "/m/c.webm", start_ms: 1500, duration_ms: 500 },
      trim(),
    );
    const back = chooseTake(clips, "a");
    expect(activeTakes(back).map((c) => c.id)).toEqual(["a"]);
    expect(chooseTake(back, "missing")).toBe(back);
  });

  test("a third take joins the same group, numbered after the others", () => {
    const t = trim();
    const two = withTake(
      [first],
      { id: "c", path: "/m/c.webm", start_ms: 1000, duration_ms: 2000 },
      t,
    );
    const three = withTake(
      two.clips,
      { id: "d", path: "/m/d.webm", start_ms: 1200, duration_ms: 900 },
      t,
    );
    expect(takesInGroup(three.clips, "a").map((c) => [c.id, c.take, c.active])).toEqual([
      ["a", 1, false],
      ["c", 2, false],
      ["d", 3, true],
    ]);
  });

  test("overlap is judged on the output clock", () => {
    const t = trim({ speed: 2 });
    const r = withTake(
      [first],
      { id: "c", path: "/m/c.webm", start_ms: 4000, duration_ms: 500 },
      t,
    );
    expect(r.replaced).toBe(1);
    const apart = withTake(
      [first],
      { id: "c", path: "/m/c.webm", start_ms: 5000, duration_ms: 500 },
      t,
    );
    expect(apart.replaced).toBe(0);
  });

  test("touching ends are not an overlap, and the first take replaces nothing", () => {
    const r = withTake(
      [first],
      { id: "c", path: "/m/c.webm", start_ms: 3000, duration_ms: 500 },
      trim(),
    );
    expect(r.replaced).toBe(0);
    expect(activeTakes(r.clips).map((c) => c.id)).toEqual(["a", "c"]);
    const lone = withTake(
      undefined,
      { id: "x", path: "/m/x.webm", start_ms: 0, duration_ms: 500 },
      trim(),
    );
    expect(lone.replaced).toBe(0);
    expect(lone.clips[0]).toMatchObject({ group: "x", take: 1, active: true, gain: 1 });
  });

  test("a retake keeps the gain the earlier take had", () => {
    const quiet = { ...first, gain: 0.5 };
    const r = withTake(
      [quiet],
      { id: "c", path: "/m/c.webm", start_ms: 1000, duration_ms: 500 },
      trim(),
    );
    expect(r.clips.find((c) => c.id === "c")?.gain).toBe(0.5);
  });

  test("removing the active take hands over to the newest alternate", () => {
    const t = trim();
    const two = withTake(
      [first],
      { id: "c", path: "/m/c.webm", start_ms: 1000, duration_ms: 500 },
      t,
    );
    const three = withTake(
      two.clips,
      { id: "d", path: "/m/d.webm", start_ms: 1000, duration_ms: 500 },
      t,
    );
    expect(activeTakes(removeTake(three.clips, "d")).map((c) => c.id)).toEqual(["c"]);
    expect(activeTakes(removeTake(three.clips, "a")).map((c) => c.id)).toEqual(["d"]);
    expect(removeTake([later], "b")).toEqual([]);
    expect(removeTake(undefined, "a")).toEqual([]);
  });
});

describe("track and take controls", () => {
  test("mute and solo exclude each other", () => {
    expect(audition({}, "mute")).toEqual({ voiceover_mute: true, voiceover_solo: false });
    expect(audition({ voiceover_mute: true }, "solo")).toEqual({
      voiceover_solo: true,
      voiceover_mute: false,
    });
    expect(audition({ voiceover_solo: true }, "solo")).toEqual({
      voiceover_solo: false,
      voiceover_mute: false,
    });
  });

  test("take gain is clamped and labelled in dB", () => {
    expect(setTakeGain([take({ id: "a" })], "a", 9)[0]?.gain).toBe(2);
    expect(setTakeGain([take({ id: "a" })], "a", -1)[0]?.gain).toBe(0);
    expect(setTakeGain([take({ id: "a" })], "a", Number.NaN)[0]?.gain).toBe(1);
    expect(gainLabel(1)).toBe("0 dB");
    expect(gainLabel(0.5)).toBe("−6.0 dB");
    expect(gainLabel(2)).toBe("+6.0 dB");
    expect(gainLabel(0)).toBe("Silent");
  });

  test("the level meter is 0 for silence and saturates at 1", () => {
    expect(levelFromSamples(new Float32Array(64))).toBe(0);
    expect(levelFromSamples(new Float32Array(64).fill(1))).toBe(1);
    expect(levelFromSamples(new Float32Array(0))).toBe(0);
  });

  test("take lengths read naturally", () => {
    expect(takeLabel(1500)).toBe("1.5s");
    expect(takeLabel(65_000)).toBe("1:05");
  });
});

describe("take trim edges", () => {
  const t = trim({ cuts: [[2500, 3000]], speed_ramps: [{ id: "r", start_ms: 0, end_ms: 1000, speed: 2 }] });

  test("trimming the start leaves the rest of the take where it plays", () => {
    const clip = take({ duration_ms: 3000 });
    const before = takeSpan(clip, t);
    const next = trimTakeEdge(clip, "start", before.outStart + 700, t);
    expect(next.in_ms).toBe(700);
    const after = takeSpan(next, t);
    expect(after.outStart).toBeCloseTo(before.outStart + 700, 0);
    expect(after.outEnd).toBeCloseTo(before.outEnd, 0);
    expect(voiceOverCursor(next, before.outStart + 1500, t)).toBeCloseTo(1.5, 2);
  });

  test("trimming the end shortens the take and never runs past the file", () => {
    const clip = take({ duration_ms: 3000, in_ms: 500 });
    const span = takeSpan(clip, t);
    expect(trimTakeEdge(clip, "end", span.outEnd - 1000, t).out_ms).toBe(2000);
    expect(trimTakeEdge(clip, "end", span.outEnd + 5000, t).out_ms).toBeUndefined();
  });

  test("a take keeps at least its minimum length and never starts before its file", () => {
    const clip = take({ duration_ms: 3000, in_ms: 1000, out_ms: 2000 });
    const span = takeSpan(clip, t);
    expect(trimTakeEdge(clip, "start", span.outEnd, t).in_ms).toBe(1600);
    expect(trimTakeEdge(clip, "end", span.outStart, t).out_ms).toBe(1400);
    expect(trimTakeEdge(clip, "start", span.outStart - 9000, t).in_ms).toBeUndefined();
  });

  test("an edge that does not move returns the same take", () => {
    const clip = take();
    expect(trimTakeEdge(clip, "start", takeSpan(clip, t).outStart, t)).toBe(clip);
  });

  test("a trim changes only that take", () => {
    const clips = [take(), take({ id: "vo-2", start_ms: 9000 })];
    const next = setTakeTrim(clips, "vo-1", { start_ms: 2300, in_ms: 300, out_ms: 1500 });
    expect(next[0]).toMatchObject({ start_ms: 2300, in_ms: 300, out_ms: 1500 });
    expect(next[1]).toBe(clips[1]);
  });
});
