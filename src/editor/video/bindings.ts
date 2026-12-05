import { PAUSE_CUT_MS } from "./projectEdits";
import type { HoldSource } from "./useVideoPlayer";

export interface VideoKeyActions {
  undo: () => void;
  redo: () => void;
  togglePlay: () => void;
  stepFrames: (frames: number) => number;
  shuttle: (dir: -1 | 0 | 1) => { dir: number; rate: number };
  isMoving: () => boolean;
  beginHold: (source: HoldSource) => void;
  endHold: () => void;
  holdSource: () => HoldSource | null;
  playhead: () => number;
  seekTo: (ms: number) => number;
  flashOsd: (msg: string) => void;
  volume: () => number;
  setVolume: (v: number) => number;
  togglePip: () => void;
  toggleMute: () => void;
  toggleFullscreen: () => void;
  setTrimPoint: (side: "in" | "out") => void;
  cutAtPlayhead: () => void;
  addZoomAtPlayhead: () => void;
  addSpeedRampAtPlayhead: () => void;
  addCaptionAtPlayhead: () => void;
  addMarkAtPlayhead: () => void;
  toggleVoiceOver: () => void;
  jumpMarker: (dir: -1 | 1) => void;
  deleteSelected: () => boolean;
  duplicateSelected: () => boolean;
  /** Esc's first step; false when there was nothing to step out of. */
  escape: () => boolean;
  compare: (on: boolean) => void;
  toggleStats: () => void;
}

export type VideoCommand = (e: KeyboardEvent, a: VideoKeyActions) => void;

export interface VideoBinding {
  section: "Playback" | "Editing";
  keys: string[];
  label: string;
  commands?: Partial<Record<string, VideoCommand>>;
}

const MOD = typeof navigator !== "undefined" && /Mac/i.test(navigator.platform) ? "⌘" : "Ctrl";

export const VIDEO_BINDINGS: VideoBinding[] = [
  { section: "Playback", keys: ["Space"], label: "Play or pause; hold to play faster" },
  {
    section: "Playback",
    keys: ["J", "K", "L"],
    label: "Shuttle back, pause, forward",
    commands: {
      KeyJ: (_e, a) => a.shuttle(-1),
      KeyK: (_e, a) => (a.isMoving() ? a.shuttle(0) : a.togglePlay()),
      KeyL: (_e, a) => a.shuttle(1),
    },
  },
  { section: "Playback", keys: ["←", "→"], label: "Step one frame" },
  { section: "Playback", keys: ["Shift", "←"], label: "Seek 1 s; hold to seek faster" },
  { section: "Playback", keys: ["↑", "↓"], label: "Volume" },
  { section: "Playback", keys: ["\\"], label: "Hold to compare with the original recording" },
  { section: "Playback", keys: ["Shift", "F12"], label: "Preview stats" },
  {
    section: "Playback",
    keys: ["M"],
    label: "Mute",
    commands: { KeyM: (_e, a) => a.toggleMute() },
  },
  {
    section: "Playback",
    keys: ["F"],
    label: "Full screen",
    commands: { KeyF: (_e, a) => a.toggleFullscreen() },
  },
  {
    section: "Playback",
    keys: ["Shift", "I"],
    label: "Picture in picture",
    commands: { "Shift+KeyI": (_e, a) => a.togglePip() },
  },
  {
    section: "Editing",
    keys: ["I"],
    label: "Trim in at the playhead",
    commands: { KeyI: (_e, a) => a.setTrimPoint("in") },
  },
  {
    section: "Editing",
    keys: ["O"],
    label: "Trim out at the playhead",
    commands: { KeyO: (_e, a) => a.setTrimPoint("out") },
  },
  {
    section: "Editing",
    keys: ["S"],
    label: `Remove the next ${PAUSE_CUT_MS / 1000} s`,
    commands: { KeyS: (_e, a) => a.cutAtPlayhead() },
  },
  {
    section: "Editing",
    keys: ["Z"],
    label: "Add a zoom at the playhead",
    commands: { KeyZ: (_e, a) => a.addZoomAtPlayhead() },
  },
  {
    section: "Editing",
    keys: ["R"],
    label: "Add a speed ramp at the playhead",
    commands: { KeyR: (_e, a) => a.addSpeedRampAtPlayhead() },
  },
  {
    section: "Editing",
    keys: ["C"],
    label: "Add a caption at the playhead",
    commands: { KeyC: (_e, a) => a.addCaptionAtPlayhead() },
  },
  {
    section: "Editing",
    keys: ["H"],
    label: "Hide a region at the playhead",
    commands: { KeyH: (_e, a) => a.addMarkAtPlayhead() },
  },
  {
    section: "Editing",
    keys: ["V"],
    label: "Record a voice-over; press again to stop",
    commands: { KeyV: (_e, a) => a.toggleVoiceOver() },
  },
  {
    section: "Editing",
    keys: ["[", "]"],
    label: "Jump to the previous or next mark",
    commands: {
      BracketLeft: (_e, a) => a.jumpMarker(-1),
      BracketRight: (_e, a) => a.jumpMarker(1),
    },
  },
  { section: "Editing", keys: ["Delete"], label: "Delete the selected zoom or hidden region" },
  {
    section: "Editing",
    keys: [MOD, "D"],
    label: "Duplicate the selected zoom or hidden region",
  },
  { section: "Editing", keys: ["Shift", "F10"], label: "Open the menu for what has focus" },
  { section: "Editing", keys: [MOD, "Z"], label: "Undo" },
  { section: "Editing", keys: [MOD, "Shift", "Z"], label: "Redo" },
  {
    section: "Editing",
    keys: ["Esc"],
    label: "Cancel a voice-over, deselect, then step out one panel at a time",
  },
];

export const COMMANDS: Partial<Record<string, VideoCommand>> = Object.assign(
  {},
  ...VIDEO_BINDINGS.map((b) => b.commands ?? {}),
);

export function commandFor(e: Pick<KeyboardEvent, "code" | "shiftKey">) {
  if (e.shiftKey) return COMMANDS[`Shift+${e.code}`] ?? COMMANDS[e.code];
  return COMMANDS[e.code];
}
