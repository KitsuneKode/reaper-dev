import { describe, expect, test } from "bun:test";
import {
  DEFAULT_MONITOR_TRANSITION_MS,
  easeOutCubic,
  hasMonitorTransitions,
  MONITOR_SLIDE,
  type MonitorProject,
  MONITOR_PRESTART_MS,
  monitorDirection,
  monitorsInUse,
  monitorTransitionAt,
} from "../src/lib/monitorTransition";
import type { MonitorTrack } from "../src/lib/types";

const left: MonitorTrack = {
  name: "DP-1",
  x: 0,
  y: 0,
  width: 2560,
  height: 1440,
  video_path: "/v/dp1.mp4",
};
const right: MonitorTrack = {
  name: "HDMI-A-1",
  x: 2560,
  y: 0,
  width: 1920,
  height: 1080,
  video_path: "/v/hdmi.mp4",
};
const below: MonitorTrack = {
  name: "eDP-1",
  x: 0,
  y: 1440,
  width: 2560,
  height: 1440,
  video_path: "/v/edp.mp4",
};

const project: MonitorProject = {
  monitor_tracks: [left, right, below],
  monitor_switches: [
    { t_ms: 5000, from_monitor: "HDMI-A-1", to_monitor: "eDP-1" },
    { t_ms: 1000, from_monitor: "DP-1", to_monitor: "HDMI-A-1" },
  ],
};

describe("monitor transition math", () => {
  test("cubic ease-out is clamped and front-loaded", () => {
    expect(easeOutCubic(-1)).toBe(0);
    expect(easeOutCubic(0)).toBe(0);
    expect(easeOutCubic(1)).toBe(1);
    expect(easeOutCubic(2)).toBe(1);
    expect(easeOutCubic(0.5)).toBeCloseTo(0.875, 6);
  });

  test("direction follows the physical layout between monitor centres", () => {
    const d = monitorDirection(left, right);
    expect(d.x).toBeGreaterThan(0.99);
    expect(Math.abs(d.y)).toBeLessThan(0.15);
    expect(Math.hypot(d.x, d.y)).toBeCloseTo(1, 6);
    const down = monitorDirection(left, below);
    expect(down).toEqual({ x: 0, y: 1 });
    expect(monitorDirection(left, left)).toEqual({ x: 1, y: 0 });
  });

  test("only multi-monitor recordings with switches transition", () => {
    expect(hasMonitorTransitions({})).toBe(false);
    expect(
      hasMonitorTransitions({ monitor_tracks: [left], monitor_switches: project.monitor_switches }),
    ).toBe(false);
    expect(hasMonitorTransitions({ monitor_tracks: [left, right], monitor_switches: [] })).toBe(
      false,
    );
    expect(monitorTransitionAt({}, 0)).toBeNull();
    expect(hasMonitorTransitions(project)).toBe(true);
  });

  test("the first switch's source is shown before it, the target after the window", () => {
    expect(monitorTransitionAt(project, 0)?.layers).toEqual([
      { monitor: "DP-1", dx: 0, dy: 0, alpha: 1 },
    ]);
    const after = monitorTransitionAt(project, 1000 + DEFAULT_MONITOR_TRANSITION_MS + 1);
    expect(after?.active).toBe("HDMI-A-1");
    expect(after?.progress).toBeNull();
    expect(monitorTransitionAt(project, 9000)?.active).toBe("eDP-1");
  });

  test("mid-transition slides away from the source and crossfades in the target", () => {
    const f = monitorTransitionAt(project, 1000 + DEFAULT_MONITOR_TRANSITION_MS / 2)!;
    const e = easeOutCubic(0.5);
    expect(f.progress).toBeCloseTo(0.5, 6);
    const [from, to] = f.layers;
    expect(from!.monitor).toBe("DP-1");
    expect(to!.monitor).toBe("HDMI-A-1");
    expect(from!.dx).toBeLessThan(0);
    expect(to!.dx).toBeGreaterThan(0);
    expect(from!.alpha).toBeCloseTo(1 - e, 6);
    expect(to!.alpha).toBeCloseTo(e, 6);
    expect(Math.abs(from!.dx) + Math.abs(to!.dx)).toBeCloseTo(
      MONITOR_SLIDE * monitorDirection(left, right).x,
      6,
    );
  });

  test("vertical layouts slide vertically and custom durations are honoured", () => {
    const f = monitorTransitionAt({ ...project, monitor_transition_ms: 1000 }, 5000 + 100)!;
    expect(f.layers[0]!.dy).toBeLessThan(0);
    expect(f.layers[1]!.dy).toBeGreaterThan(0);
    expect(f.progress).toBeCloseTo(0.1, 6);
  });

  test("a transition never runs past the next switch", () => {
    const tight: MonitorProject = {
      monitor_tracks: [left, right],
      monitor_switches: [
        { t_ms: 1000, from_monitor: "DP-1", to_monitor: "HDMI-A-1" },
        { t_ms: 1100, from_monitor: "HDMI-A-1", to_monitor: "DP-1" },
      ],
    };
    const f = monitorTransitionAt(tight, 1050)!;
    expect(f.progress).toBeCloseTo(0.5, 6);
    expect(monitorTransitionAt(tight, 1100)!.layers[0]!.monitor).toBe("HDMI-A-1");
  });
});

const inUseAt = (t: number) => [...monitorsInUse(project, t)].toSorted();

describe("which monitor videos keep decoding", () => {
  test("between switches only the monitor on screen plays", () => {
    expect(inUseAt(3000)).toEqual(["HDMI-A-1"]);
    expect(inUseAt(500)).toEqual(["DP-1"]);
  });

  test("the incoming monitor starts shortly before its switch", () => {
    expect(inUseAt(5000 - MONITOR_PRESTART_MS - 1)).toEqual(["HDMI-A-1"]);
    expect(inUseAt(5000 - MONITOR_PRESTART_MS + 1)).toEqual(["HDMI-A-1", "eDP-1"]);
  });

  test("both monitors play while the slide between them runs, then only the new one", () => {
    expect(inUseAt(5000 + DEFAULT_MONITOR_TRANSITION_MS / 2)).toEqual(["HDMI-A-1", "eDP-1"]);
    expect(inUseAt(5000 + DEFAULT_MONITOR_TRANSITION_MS + 1)).toEqual(["eDP-1"]);
  });

  test("a take without switches decodes no monitor videos", () => {
    expect(monitorsInUse({ monitor_tracks: [left, right] }, 1000).size).toBe(0);
  });
});
