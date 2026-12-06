import { describe, expect, test } from "bun:test";
import {
  MAX_MEDIA_RATE,
  mediaPlaybackRate,
  mixDriftCorrection,
  monitorTrackMs,
  reverseStepTarget,
} from "../src/editor/video/timeline";
import type { VideoTrimRange } from "../src/lib/types";

const trim: VideoTrimRange = {
  start_ms: 0,
  end_ms: 20_000,
  cuts: [[12_000, 13_000]],
  speed: 1,
  speed_ramps: [{ id: "r", start_ms: 4_000, end_ms: 8_000, speed: 4 }],
};

describe("hold to speed up", () => {
  const idle = { dir: 0, rate: 1 };

  test("doubles the speed under the playhead rather than replacing it", () => {
    expect(mediaPlaybackRate(4, 2, idle)).toBe(8);
    expect(mediaPlaybackRate(0.5, 2, idle)).toBe(1);
    expect(mediaPlaybackRate(4, null, idle)).toBe(4);
  });

  test("stacks with a forward shuttle but never passes what media elements accept", () => {
    expect(mediaPlaybackRate(1, 2, { dir: 1, rate: 2 })).toBe(4);
    expect(mediaPlaybackRate(4, 2, { dir: 1, rate: 8 })).toBe(MAX_MEDIA_RATE);
    expect(mediaPlaybackRate(1, null, { dir: -1, rate: 4 })).toBe(1);
  });
});

describe("reverse shuttle", () => {
  test("moves at the ramp speed inside a ramp and the base speed outside it", () => {
    expect(reverseStepTarget(6_000, 100, 1, trim)).toBe(5_600);
    expect(reverseStepTarget(10_000, 100, 1, trim)).toBe(9_900);
    expect(reverseStepTarget(10_000, 100, 2, trim)).toBe(9_800);
  });

  test("still jumps back over a cut", () => {
    expect(reverseStepTarget(13_050, 100, 1, trim)).toBe(11_999);
  });
});

describe("voice-over mix drift", () => {
  test("leaves small drift alone", () => {
    expect(mixDriftCorrection(0)).toEqual({ reseek: false, factor: 1 });
    expect(mixDriftCorrection(-60)).toEqual({ reseek: false, factor: 1 });
  });

  test("nudges the rate by 1.5% between 60 and 220 ms, toward the picture", () => {
    expect(mixDriftCorrection(120)).toEqual({ reseek: false, factor: 0.985 });
    expect(mixDriftCorrection(-120)).toEqual({ reseek: false, factor: 1.015 });
    expect(mixDriftCorrection(220)).toEqual({ reseek: false, factor: 0.985 });
  });

  test("reseeks only past 220 ms", () => {
    expect(mixDriftCorrection(221)).toEqual({ reseek: true, factor: 1 });
    expect(mixDriftCorrection(-500)).toEqual({ reseek: true, factor: 1 });
  });
});

describe("secondary monitor clock", () => {
  test("matches the exporter: offset from the source, a late track holds its first frame", () => {
    expect(monitorTrackMs(600, { first_frame_offset_ms: 250 })).toBe(350);
    expect(monitorTrackMs(100, { first_frame_offset_ms: 250 })).toBe(0);
    expect(monitorTrackMs(100, { first_frame_offset_ms: -25 })).toBe(125);
    expect(monitorTrackMs(100, {})).toBe(100);
    expect(monitorTrackMs(100, undefined)).toBe(100);
  });
});
