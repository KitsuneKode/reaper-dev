import {
  ArrowLeftToLine,
  ArrowRightToLine,
  Captions,
  CopyPlus,
  EyeOff,
  Gauge,
  LayoutTemplate,
  Mic,
  Play,
  RotateCcw,
  Scissors,
  SlidersHorizontal,
  Trash2,
  Volume2,
  ZoomIn,
} from "lucide-react";
import { KEY, type MenuAction, type MenuSpec } from "../../lib/menuModel";
import { formatTimecode } from "../../lib/spring";
import type { RedactStyle, VideoProject, WebcamLayoutMode } from "../../lib/types";
import { REDACT_OPTIONS } from "../screenshot/constants";
import { SEGMENT_CUT_MS } from "./projectEdits";
import { laneOf, SPAN_NOUN, type SpanKind } from "./useTimelineEdits";

/** What a right-click on the timeline landed on. */
export type TimelineTarget =
  | { kind: SpanKind; id: string }
  | { kind: "cut"; index: number }
  | { kind: "quiet"; startMs: number; endMs: number }
  | { kind: "track"; track: string; atMs: number };

const SPAN_KINDS: ReadonlySet<string> = new Set(["zoom", "ramp", "caption", "camera", "mark"]);

/** Reads the target from the `data-menu-*` attributes on or around `el`. */
export function timelineTargetOf(el: Element, atMs: number): TimelineTarget | null {
  const item = el.closest<HTMLElement>("[data-menu-kind]");
  const kind = item?.dataset.menuKind;
  const id = item?.dataset.menuId;
  if (kind && id !== undefined && SPAN_KINDS.has(kind)) {
    return { kind: kind as SpanKind, id };
  }
  if (kind === "cut" && id !== undefined) return { kind: "cut", index: Number(id) };
  if (kind === "quiet" && id) {
    const [a, b] = id.split("-").map(Number);
    if (Number.isFinite(a) && Number.isFinite(b)) {
      return { kind: "quiet", startMs: a as number, endMs: b as number };
    }
  }
  const track = el.closest<HTMLElement>("[data-menu-track]")?.dataset.menuTrack;
  return track ? { kind: "track", track, atMs } : null;
}

export interface TimelineMenuActions {
  seek: (ms: number) => void;
  cutAt: (ms: number) => void;
  trimAt: (side: "in" | "out", ms: number) => void;
  addZoomAt: (ms: number) => void;
  addRampAt: (ms: number) => void;
  addCaptionAt: (ms: number) => void;
  addMarkAt: (ms: number) => void;
  toggleMute: () => void;
  toggleVoiceMute: () => void;
  openZoom: (id: string) => void;
  selectMark: (id: string) => void;
  duplicate: (kind: SpanKind, id: string) => void;
  remove: (kind: SpanKind, id: string) => void;
  setZoomScale: (id: string, scale: number) => void;
  setRampSpeed: (id: string, speed: number) => void;
  setCameraMode: (id: string, mode: WebcamLayoutMode) => void;
  setMarkStyle: (id: string, style: RedactStyle) => void;
  restoreCut: (index: number) => void;
  cutSpan: (startMs: number, endMs: number) => void;
}

export interface TimelineMenuState {
  project: VideoProject;
  muted: boolean;
  voiceMuted: boolean;
  hasTakes: boolean;
}

export const ZOOM_DEPTHS = [1.25, 1.5, 1.75, 2, 2.5] as const;
export const RAMP_SPEEDS = [1.5, 2, 3, 4] as const;
const CAM_LAYOUTS: { value: WebcamLayoutMode; label: string }[] = [
  { value: "bubble", label: "Bubble" },
  { value: "fullscreen", label: "Full" },
  { value: "split", label: "Split" },
  { value: "hidden", label: "Hidden" },
];

const times = (v: number) => `${v}×`;

function nearest(values: readonly number[], v: number): string {
  let best = values[0] ?? v;
  for (const x of values) if (Math.abs(x - v) < Math.abs(best - v)) best = x;
  return String(best);
}

function spanMenu(
  kind: SpanKind,
  id: string,
  s: TimelineMenuState,
  a: TimelineMenuActions,
): MenuSpec | null {
  const span = laneOf(s.project, kind).list.find((x) => x.id === id);
  if (!span) return null;
  const range = `${formatTimecode(span.start_ms)}–${formatTimecode(span.end_ms)}`;
  const items: MenuAction[] = [
    {
      id: "seek",
      group: "go",
      label: "Play from its start",
      icon: Play,
      onSelect: () => a.seek(span.start_ms),
    },
  ];
  const p = s.project;
  if (kind === "zoom") {
    const z = p.zooms.find((x) => x.id === id);
    items.push(
      {
        id: "settings",
        group: "go",
        label: "Zoom settings",
        icon: SlidersHorizontal,
        keys: [KEY.enter],
        onSelect: () => a.openZoom(id),
      },
      {
        id: "depth",
        group: "edit",
        label: "Depth",
        icon: ZoomIn,
        choices: {
          value: nearest(ZOOM_DEPTHS, z?.scale ?? 1.5),
          options: ZOOM_DEPTHS.map((v) => ({ value: String(v), label: times(v) })),
          onChoose: (v) => a.setZoomScale(id, Number(v)),
        },
      },
    );
  }
  if (kind === "ramp") {
    const r = (p.trim.speed_ramps ?? []).find((x) => x.id === id);
    items.push({
      id: "speed",
      group: "edit",
      label: "Speed",
      icon: Gauge,
      choices: {
        value: nearest(RAMP_SPEEDS, r?.speed ?? 2),
        options: RAMP_SPEEDS.map((v) => ({ value: String(v), label: times(v) })),
        onChoose: (v) => a.setRampSpeed(id, Number(v)),
      },
    });
  }
  if (kind === "camera") {
    const kf = (p.webcam?.keyframes ?? []).find((x) => x.id === id);
    items.push({
      id: "layout",
      group: "edit",
      label: "Layout",
      icon: LayoutTemplate,
      choices: {
        value: kf?.mode ?? "bubble",
        options: CAM_LAYOUTS,
        onChoose: (v) => a.setCameraMode(id, v as WebcamLayoutMode),
      },
    });
  }
  if (kind === "mark") {
    const m = (p.annotations ?? []).find((x) => x.id === id);
    items.push(
      {
        id: "select",
        group: "go",
        label: "Select",
        icon: EyeOff,
        keys: [KEY.enter],
        onSelect: () => a.selectMark(id),
      },
      {
        id: "style",
        group: "edit",
        label: "Style",
        icon: SlidersHorizontal,
        choices: {
          value: m?.redact_style ?? "pixelate",
          options: REDACT_OPTIONS,
          onChoose: (v) => a.setMarkStyle(id, v as RedactStyle),
        },
      },
    );
  }
  const selectable = kind === "zoom" || kind === "mark";
  items.push(
    {
      id: "duplicate",
      group: "edit",
      label: "Duplicate",
      icon: CopyPlus,
      keys: selectable ? [KEY.mod, "D"] : undefined,
      onSelect: () => a.duplicate(kind, id),
    },
    {
      id: "delete",
      label: "Delete",
      icon: Trash2,
      keys: selectable ? [KEY.del] : undefined,
      destructive: true,
      onSelect: () => a.remove(kind, id),
    },
  );
  return { title: `${SPAN_NOUN[kind]} · ${range}`, items };
}

function trackMenu(
  track: string,
  atMs: number,
  s: TimelineMenuState,
  a: TimelineMenuActions,
): MenuSpec {
  const { trim } = s.project;
  const inside = atMs > trim.start_ms && atMs < trim.end_ms;
  const items: MenuAction[] = [
    {
      id: "seek",
      group: "go",
      label: "Move the playhead here",
      icon: Play,
      onSelect: () => a.seek(atMs),
    },
    {
      id: "cut",
      group: "cut",
      label: `Cut ${SEGMENT_CUT_MS / 1000} s segment here`,
      icon: Scissors,
      keys: ["S"],
      disabled: !inside,
      onSelect: () => a.cutAt(atMs),
    },
    {
      id: "trim-in",
      group: "cut",
      label: "Trim the start to here",
      icon: ArrowLeftToLine,
      keys: ["I"],
      disabled: atMs >= trim.end_ms,
      onSelect: () => a.trimAt("in", atMs),
    },
    {
      id: "trim-out",
      group: "cut",
      label: "Trim the end to here",
      icon: ArrowRightToLine,
      keys: ["O"],
      disabled: atMs <= trim.start_ms,
      onSelect: () => a.trimAt("out", atMs),
    },
    {
      id: "add-zoom",
      group: "add",
      label: "Add a zoom here",
      icon: ZoomIn,
      keys: ["Z"],
      onSelect: () => a.addZoomAt(atMs),
    },
    {
      id: "add-ramp",
      group: "add",
      label: "Add a speed ramp here",
      icon: Gauge,
      keys: ["R"],
      onSelect: () => a.addRampAt(atMs),
    },
    {
      id: "add-caption",
      group: "add",
      label: "Add a caption here",
      icon: Captions,
      keys: ["C"],
      onSelect: () => a.addCaptionAt(atMs),
    },
    {
      id: "add-mark",
      group: "add",
      label: "Hide a region here",
      icon: EyeOff,
      keys: ["H"],
      onSelect: () => a.addMarkAt(atMs),
    },
    {
      id: "mute",
      group: "audio",
      label: "Mute the preview",
      icon: Volume2,
      keys: ["M"],
      checked: s.muted,
      hidden: track !== "audio" && track !== "video",
      onSelect: a.toggleMute,
    },
    {
      id: "voice-mute",
      group: "audio",
      label: "Mute the voice-over",
      icon: Mic,
      checked: s.voiceMuted,
      hidden: !s.hasTakes || track !== "voice",
      onSelect: a.toggleVoiceMute,
    },
  ];
  return { title: `At ${formatTimecode(atMs)}`, items };
}

/** The menu for a right-click on the timeline, or null where there is nothing to offer. */
export function timelineMenu(
  target: TimelineTarget,
  s: TimelineMenuState,
  a: TimelineMenuActions,
): MenuSpec | null {
  switch (target.kind) {
    case "cut": {
      const cut = s.project.trim.cuts[target.index];
      if (!cut) return null;
      return {
        title: `Cut · ${formatTimecode(cut[0])}–${formatTimecode(cut[1])}`,
        items: [
          {
            id: "restore",
            label: "Restore this part",
            icon: RotateCcw,
            onSelect: () => a.restoreCut(target.index),
          },
        ],
      };
    }
    case "quiet":
      return {
        title: `Quiet pause · ${((target.endMs - target.startMs) / 1000).toFixed(1)} s`,
        items: [
          {
            id: "play",
            label: "Play from here",
            icon: Play,
            onSelect: () => a.seek(target.startMs),
          },
          {
            id: "ripple",
            label: "Ripple delete this pause",
            icon: Scissors,
            onSelect: () => a.cutSpan(target.startMs, target.endMs),
          },
        ],
      };
    case "track":
      return trackMenu(target.track, target.atMs, s, a);
    default:
      return spanMenu(target.kind, target.id, s, a);
  }
}
