import { describe, expect, test } from "bun:test";
import {
  evaluateCamera,
  evaluateSmoothZoomAt,
  evaluateTransitionAt,
  evaluateZoomAt,
  followZoomCenter,
  formatPillTimer,
  formatTimecode,
  sampleCursorAt,
} from "./spring";
import { clampRangeDrag, detectQuietSpans } from "../editor/video/timeline";
import type { CursorSample, ZoomKeyframe } from "./types";

describe("Reaper camera spring & auto-zoom evaluator", () => {
  const zooms: ZoomKeyframe[] = [
    {
      id: "z1",
      start_ms: 1000,
      end_ms: 3000,
      target_x: 0.75,
      target_y: 0.25,
      scale: 1.8,
      easing: "smooth",
    },
  ];
  const samples: CursorSample[] = [
    { t_ms: 0, x: 0.2, y: 0.2, clicked: false },
    { t_ms: 1000, x: 0.75, y: 0.25, clicked: true, button: "left" },
    { t_ms: 2000, x: 0.8, y: 0.3, clicked: false },
  ];

  test("ramps zoom smoothly into and out of keyframes", () => {
    expect(evaluateZoomAt(500, zooms).scale).toBe(1);
    const mid = evaluateZoomAt(2000, zooms);
    expect(mid.scale).toBeCloseTo(1.8, 3);
    expect(mid.cx).toBeCloseTo(0.75, 3);
    expect(mid.cy).toBeCloseTo(0.25, 3);
    expect(evaluateZoomAt(3500, zooms).scale).toBe(1);
  });

  test("interpolates cursor and triggers click ripple window", () => {
    const atClick = sampleCursorAt(1200, samples, true);
    expect(atClick.ripple).not.toBeNull();
    expect(atClick.ripple!).toBeGreaterThan(0);
    expect(atClick.ripple!).toBeLessThan(1);
    expect(sampleCursorAt(1900, samples, true).ripple).toBeNull();
  });

  test("evaluates full camera with keystroke overlay and formats timers", () => {
    const cam = evaluateCamera(1200, zooms, samples, [{ t_ms: 1000, label: "Super + R" }], true);
    expect(cam.activeKeystroke).toBe("Super + R");
    expect(cam.scale).toBeGreaterThan(1);
    expect(formatTimecode(4250)).toBe("00:04.2");
    expect(formatPillTimer(65000)).toBe("1:05");
  });

  test("evaluates cut, fade, dissolve, and zoom-punch transitions consistently with Rust", () => {
    const trim = {
      start_ms: 0,
      end_ms: 10_000,
      cuts: [[4_000, 5_000] as [number, number]],
      speed: 1,
    };
    expect(evaluateTransitionAt(4_000, trim, "cut")).toEqual({
      sceneAlpha: 1,
      zoomBoost: 1,
      dipBlack: 0,
    });
    const fadeCut = evaluateTransitionAt(3_999, trim, "fade");
    expect(fadeCut.dipBlack).toBeGreaterThan(0.9);
    expect(fadeCut.zoomBoost).toBe(1);
    const fadeMid = evaluateTransitionAt(2_000, trim, "fade");
    expect(fadeMid.dipBlack).toBe(0);
    expect(fadeMid.sceneAlpha).toBe(1);
    const dissolveCut = evaluateTransitionAt(5_001, trim, "dissolve");
    expect(dissolveCut.sceneAlpha).toBeLessThan(0.3);
    const punchCut = evaluateTransitionAt(4_000, trim, "zoom-punch");
    expect(punchCut.zoomBoost).toBeGreaterThan(1.13);
    expect(evaluateTransitionAt(0, trim, "zoom-punch").sceneAlpha).toBe(0);
  });

  test("detects uncut quiet spans and snaps dragged timeline ranges cleanly", () => {
    const peaks = [
      ...Array.from({ length: 10 }, () => 0.4),
      ...Array.from({ length: 10 }, () => 0.01),
      ...Array.from({ length: 10 }, () => 0.5),
    ];
    const spans = detectQuietSpans(peaks, 9_000, { start_ms: 0, end_ms: 9_000, cuts: [] });
    expect(spans).toEqual([[3_000, 6_000]]);
    const moved = clampRangeDrag("move", 1_000, 2_500, 960, 400, 0, 9_000, [2_000], 100);
    expect(moved).toEqual({ start: 2_000, end: 3_500, snapMs: 2_000 });
    const resized = clampRangeDrag("end", 1_000, 2_500, -2_400, 400, 0, 9_000, [], 100);
    expect(resized.end).toBe(1_400);
  });

  test("snaps cursor across monitor transitions and glides zoomed deadzone smoothly", () => {
    const cross: CursorSample[] = [
      { t_ms: 0, x: 0.02, y: 0.5, clicked: false, monitor: "DP-3" },
      { t_ms: 100, x: 0.98, y: 0.5, clicked: false, monitor: "eDP-1" },
    ];
    expect(sampleCursorAt(50, cross, true).x).toBeCloseTo(0.02, 5);
    const locked = followZoomCenter(0.5, 0.5, 2, 0.55, 0.5, true);
    expect(locked.cx).toBeCloseTo(0.5, 5);
    const pulled = followZoomCenter(0.5, 0.5, 2, 0.9, 0.5, true);
    expect(pulled.cx).toBeGreaterThan(0.5);
    expect(pulled.cx).toBeLessThan(0.9);
  });

  test("pans smoothly between back-to-back zooms without dipping to 1.0x", () => {
    const pair: ZoomKeyframe[] = [
      {
        id: "z1",
        start_ms: 1000,
        end_ms: 3000,
        target_x: 0.2,
        target_y: 0.3,
        scale: 1.8,
        easing: "smooth",
      },
      {
        id: "z2",
        start_ms: 3300,
        end_ms: 5300,
        target_x: 0.8,
        target_y: 0.7,
        scale: 2.0,
        easing: "smooth",
      },
    ];
    const mid = evaluateSmoothZoomAt(3150, pair);
    expect(mid.scale).toBeGreaterThan(1.75);
    expect(mid.cx).toBeGreaterThan(0.2);
    expect(mid.cx).toBeLessThan(0.8);
  });
});
