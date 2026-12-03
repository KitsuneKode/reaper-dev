import type { MonitorSwitch, MonitorTrack, VideoProject } from "./types";

export const DEFAULT_MONITOR_TRANSITION_MS = 320;
export const MONITOR_SLIDE = 0.6;

export type MonitorProject = Pick<
  VideoProject,
  "monitor_tracks" | "monitor_switches" | "monitor_transition_ms"
>;

export interface MonitorLayer {
  monitor: string;
  dx: number;
  dy: number;
  alpha: number;
}

export interface MonitorFrame {
  active: string;
  progress: number | null;
  layers: MonitorLayer[];
}

export function easeOutCubic(p: number): number {
  const t = Math.max(0, Math.min(1, p));
  return 1 - (1 - t) ** 3;
}

export function hasMonitorTransitions(p: MonitorProject): boolean {
  return (p.monitor_tracks?.length ?? 0) > 1 && (p.monitor_switches?.length ?? 0) > 0;
}

export function sortedSwitches(p: MonitorProject): MonitorSwitch[] {
  return (p.monitor_switches ?? []).toSorted((a, b) => a.t_ms - b.t_ms);
}

export function monitorDirection(
  from: MonitorTrack | undefined,
  to: MonitorTrack | undefined,
): { x: number; y: number } {
  if (!from || !to) return { x: 1, y: 0 };
  const dx = to.x + to.width / 2 - (from.x + from.width / 2);
  const dy = to.y + to.height / 2 - (from.y + from.height / 2);
  const len = Math.hypot(dx, dy);
  if (len < 1e-6) return { x: 1, y: 0 };
  return { x: dx / len, y: dy / len };
}

export function monitorTransitionAt(
  p: MonitorProject,
  tMs: number,
  slide = MONITOR_SLIDE,
): MonitorFrame | null {
  if (!hasMonitorTransitions(p)) return null;
  const tracks = p.monitor_tracks ?? [];
  const byName = new Map(tracks.map((t) => [t.name, t]));
  const switches = sortedSwitches(p);
  const duration = Math.max(0, p.monitor_transition_ms ?? DEFAULT_MONITOR_TRANSITION_MS);
  const first = switches[0]!;
  let active = byName.has(first.from_monitor)
    ? first.from_monitor
    : (tracks[0]?.name ?? first.from_monitor);
  for (let i = 0; i < switches.length; i++) {
    const sw = switches[i]!;
    if (tMs < sw.t_ms) break;
    const next = switches[i + 1];
    const window = Math.min(duration, next ? Math.max(0, next.t_ms - sw.t_ms) : duration);
    const local = tMs - sw.t_ms;
    if (window > 0 && local < window) {
      const progress = local / window;
      const e = easeOutCubic(progress);
      const dir = monitorDirection(byName.get(sw.from_monitor), byName.get(sw.to_monitor));
      return {
        active: sw.to_monitor,
        progress,
        layers: [
          {
            monitor: sw.from_monitor,
            dx: -dir.x * slide * e,
            dy: -dir.y * slide * e,
            alpha: 1 - e,
          },
          {
            monitor: sw.to_monitor,
            dx: dir.x * slide * (1 - e),
            dy: dir.y * slide * (1 - e),
            alpha: e,
          },
        ],
      };
    }
    active = sw.to_monitor;
  }
  return { active, progress: null, layers: [{ monitor: active, dx: 0, dy: 0, alpha: 1 }] };
}

/** How long before a switch the incoming monitor starts decoding, so its first frame is ready. */
export const MONITOR_PRESTART_MS = 400;

/**
 * The monitor videos the preview needs at `tMs`: the ones drawn now, and both sides of any
 * switch in the next `leadMs`. Every other monitor video can stay paused. Empty when the
 * preview draws the main video instead.
 */
export function monitorsInUse(
  p: MonitorProject,
  tMs: number,
  leadMs = MONITOR_PRESTART_MS,
): Set<string> {
  const frame = monitorTransitionAt(p, tMs);
  const out = new Set<string>();
  if (!frame) return out;
  for (const layer of frame.layers) out.add(layer.monitor);
  for (const sw of p.monitor_switches ?? []) {
    if (sw.t_ms > tMs && sw.t_ms <= tMs + leadMs) {
      out.add(sw.from_monitor);
      out.add(sw.to_monitor);
    }
  }
  return out;
}
