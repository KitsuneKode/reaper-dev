import { describe, expect, test } from "bun:test";
import {
  secondaryMonitorTracks,
  selectScheduledMonitors,
} from "../src/editor/video/decoderScheduler";
import type { MonitorSwitch, MonitorTrack } from "../src/lib/types";

describe("decoder scheduler", () => {
  const tracks: MonitorTrack[] = [
    {
      name: "DP-3",
      video_path: "/tmp/a.mp4",
      proxy_path: "/tmp/a.proxy.mp4",
      width: 2560,
      height: 1440,
      x: 0,
      y: 0,
    },
    {
      name: "eDP-1",
      video_path: "/tmp/b.mp4",
      proxy_path: "/tmp/b.proxy.mp4",
      width: 1920,
      height: 1080,
      x: 2560,
      y: 0,
    },
    {
      name: "HDMI-A-1",
      video_path: "/tmp/c.mp4",
      proxy_path: "/tmp/c.proxy.mp4",
      width: 1920,
      height: 1080,
      x: -1920,
      y: 0,
    },
  ];

  const switches: MonitorSwitch[] = [
    { t_ms: 5000, from_monitor: "DP-3", to_monitor: "eDP-1" },
    { t_ms: 14000, from_monitor: "eDP-1", to_monitor: "HDMI-A-1" },
  ];

  test("schedules only 1 active + at most 1 prewarmed monitor near a switch", () => {
    expect(selectScheduledMonitors(tracks, switches, 1000)).toEqual({
      active: "DP-3",
      prewarm: null,
    });
    expect(selectScheduledMonitors(tracks, switches, 3500)).toEqual({
      active: "DP-3",
      prewarm: "eDP-1",
    });
    expect(selectScheduledMonitors(tracks, switches, 6000)).toEqual({
      active: "eDP-1",
      prewarm: null,
    });
    expect(selectScheduledMonitors(tracks, switches, 12500)).toEqual({
      active: "eDP-1",
      prewarm: "HDMI-A-1",
    });
  });

  test("deduplicates primary monitor track sharing main video src", () => {
    const { secondary, primaryMonitorNames } = secondaryMonitorTracks(
      tracks,
      "http://127.0.0.1:1421/api/media/a.proxy.mp4",
    );
    expect(primaryMonitorNames).toEqual(["DP-3"]);
    expect(secondary.map((t) => t.name)).toEqual(["eDP-1", "HDMI-A-1"]);
  });
});
