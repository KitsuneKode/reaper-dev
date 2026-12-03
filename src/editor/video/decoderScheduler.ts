import { mediaUrl } from "../../lib/bridge";
import type { MonitorSwitch, MonitorTrack, VideoProject } from "../../lib/types";

export interface ScheduledMonitors {
  active: string | null;
  prewarm: string | null;
}

const DEFAULT_PREWARM_WINDOW_MS = 2500;

/**
 * Selects at most 1 active monitor and 1 upcoming prewarmed monitor at `sourceMs`,
 * keeping hardware video decoder usage bounded even on 3+ display recordings.
 */
export function selectScheduledMonitors(
  tracks: readonly MonitorTrack[] | undefined,
  switches: readonly MonitorSwitch[] | undefined,
  sourceMs: number,
  prewarmWindowMs = DEFAULT_PREWARM_WINDOW_MS,
): ScheduledMonitors {
  if (!tracks || tracks.length === 0) return { active: null, prewarm: null };
  const primary = tracks[0]!.name;
  if (!switches || switches.length === 0) {
    return { active: primary, prewarm: null };
  }
  const sorted = switches.toSorted((a, b) => a.t_ms - b.t_ms);
  let active = primary;
  let nextUpcoming: MonitorSwitch | null = null;
  for (const sw of sorted) {
    if (sw.t_ms <= sourceMs) {
      active = sw.to_monitor;
    } else {
      nextUpcoming = sw;
      break;
    }
  }
  const prewarm =
    nextUpcoming &&
    nextUpcoming.to_monitor !== active &&
    nextUpcoming.t_ms - sourceMs <= prewarmWindowMs
      ? nextUpcoming.to_monitor
      : null;
  return { active, prewarm };
}

/**
 * Deduplicates monitor tracks against the primary `<video>` asset URL so the primary
 * monitor never allocates a second hardware video decoder for the exact same file.
 */
export function secondaryMonitorTracks(
  tracks: readonly MonitorTrack[],
  primaryVideoSrc: string | null,
): { secondary: MonitorTrack[]; primaryMonitorNames: string[] } {
  const secondary: MonitorTrack[] = [];
  const primaryMonitorNames: string[] = [];
  for (const track of tracks) {
    const resolved = mediaUrl(track.proxy_path || track.video_path);
    if (primaryVideoSrc && resolved === primaryVideoSrc) {
      primaryMonitorNames.push(track.name);
    } else {
      secondary.push(track);
    }
  }
  return { secondary, primaryMonitorNames };
}

/** Releases a `<video>` element's media pipeline and VA-API/NVDEC decoder slot cleanly. */
export function detachVideoElement(el: HTMLVideoElement | null): void {
  if (!el) return;
  el.pause();
  el.removeAttribute("src");
  el.load();
}

/**
 * Coalesces rapid scrub/drag seeks per video element: if a seek is already in flight,
 * stores only the latest target timestamp and dispatches it once `seeked` completes.
 */
export function seekVideoCoalesced(
  el: HTMLVideoElement | null,
  targetSec: number,
  pendingMap: WeakMap<HTMLVideoElement, number>,
): void {
  if (!el || el.readyState < 1) return;
  const clamped =
    Number.isFinite(el.duration) && el.duration > 0
      ? Math.max(0, Math.min(el.duration, targetSec))
      : Math.max(0, targetSec);
  if (el.seeking) {
    pendingMap.set(el, clamped);
    return;
  }
  if (Math.abs(el.currentTime - clamped) > 0.004) {
    el.currentTime = clamped;
  }
}

export function flushCoalescedSeek(
  el: HTMLVideoElement | null,
  pendingMap: WeakMap<HTMLVideoElement, number>,
): boolean {
  if (!el) return false;
  const next = pendingMap.get(el);
  if (next === undefined) return false;
  pendingMap.delete(el);
  if (Math.abs(el.currentTime - next) > 0.004) {
    el.currentTime = next;
    return true;
  }
  return false;
}

export function scheduledMonitorsForProject(
  project: VideoProject,
  sourceMs: number,
): ScheduledMonitors {
  return selectScheduledMonitors(project.monitor_tracks, project.monitor_switches, sourceMs);
}
