import { useEffect, useRef } from "react";
import { useTimeout } from "../../hooks/useTimeout";
import { isTyping } from "../../lib/dom";
import { HOLD_MS, SKIP_MS } from "./constants";
import type { HoldSource } from "./useVideoPlayer";

export interface VideoKeyActions {
  playbackDisabled?: boolean;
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
  jumpMarker: (dir: -1 | 1) => void;
  deleteSelectedZoom: () => boolean;
  escape: () => void;
}

type Command = (e: KeyboardEvent, a: VideoKeyActions) => void;

const ARROW_REPEAT_MS = 160;
const SEEK_RUN_MS = 1000;

const COMMANDS: Partial<Record<string, Command>> = {
  KeyJ: (_e, a) => a.shuttle(-1),
  KeyK: (_e, a) => {
    if (a.isMoving()) a.shuttle(0);
    else a.togglePlay();
  },
  KeyL: (_e, a) => a.shuttle(1),
  KeyI: (e, a) => (e.shiftKey ? a.togglePip() : a.setTrimPoint("in")),
  KeyO: (_e, a) => a.setTrimPoint("out"),
  KeyS: (_e, a) => a.cutAtPlayhead(),
  KeyZ: (_e, a) => a.addZoomAtPlayhead(),
  KeyR: (_e, a) => a.addSpeedRampAtPlayhead(),
  KeyC: (_e, a) => a.addCaptionAtPlayhead(),
  BracketLeft: (_e, a) => a.jumpMarker(-1),
  BracketRight: (_e, a) => a.jumpMarker(1),
  KeyM: (_e, a) => a.toggleMute(),
  KeyF: (_e, a) => a.toggleFullscreen(),
};

function handleHistoryKey(e: KeyboardEvent, a: VideoKeyActions): boolean {
  if (!(e.ctrlKey || e.metaKey) || e.altKey) return false;
  if (isTyping(e.target)) return true;
  if (e.code === "KeyZ") {
    e.preventDefault();
    if (e.shiftKey) a.redo();
    else a.undo();
  } else if (e.code === "KeyY") {
    e.preventDefault();
    a.redo();
  }
  return true;
}

const SPACE_OWNERS =
  'button, a[href], summary, [role="button"], [role="switch"], [role="checkbox"], [role="radio"], [role="menuitem"], [role="option"], [role="tab"]';

function ownsSpaceKey(target: EventTarget | null): boolean {
  return Boolean((target as HTMLElement | null)?.closest?.(SPACE_OWNERS));
}

const ARROW_OWNERS =
  '[role="radiogroup"], [role="tablist"], [role="slider"], [role="menu"], [role="listbox"], [data-slot="toggle-group"], [data-arrow-keys]';

export function ownsArrowKeys(target: EventTarget | null): boolean {
  return Boolean((target as HTMLElement | null)?.closest?.(ARROW_OWNERS));
}

const PLAYBACK_COMMAND_CODES = new Set(["KeyJ", "KeyK", "KeyL"]);

function handleCommandKey(e: KeyboardEvent, a: VideoKeyActions) {
  if (e.repeat) return;
  if (a.playbackDisabled && PLAYBACK_COMMAND_CODES.has(e.code)) {
    e.preventDefault();
    return;
  }
  const command = COMMANDS[e.code];
  if (command) {
    e.preventDefault();
    command(e, a);
    return;
  }
  if (e.code === "Delete" || e.code === "Backspace") {
    if (a.deleteSelectedZoom()) e.preventDefault();
    return;
  }
  if (e.code === "Escape" && !document.fullscreenElement) a.escape();
}

export function useVideoKeyboard(actions: VideoKeyActions) {
  const actionsRef = useRef(actions);
  const spaceTimer = useTimeout();

  useEffect(() => {
    actionsRef.current = actions;
  });

  useEffect(() => {
    let spaceDown = false;
    let lastArrowAt = 0;
    let run = { dir: 0, startMs: 0, at: 0 };

    const seekArrow = (e: KeyboardEvent, a: VideoKeyActions) => {
      const dir = e.code === "ArrowRight" ? 1 : -1;
      if (!e.shiftKey) {
        a.stepFrames(dir);
        a.flashOsd(`${dir > 0 ? "+" : "−"}1 frame`);
        return;
      }
      const now = performance.now();
      if (e.repeat && now - lastArrowAt < ARROW_REPEAT_MS) return;
      lastArrowAt = now;
      if (run.dir !== dir || now - run.at > SEEK_RUN_MS)
        run = { dir, startMs: a.playhead(), at: now };
      else run.at = now;
      const landed = a.seekTo(a.playhead() + dir * SKIP_MS);
      const delta = Math.round((landed - run.startMs) / 1000);
      a.flashOsd(`${delta >= 0 ? "+" : "−"}${Math.abs(delta)}s`);
    };

    const nudgeVolume = (e: KeyboardEvent, a: VideoKeyActions) => {
      const nv = a.setVolume(a.volume() + (e.code === "ArrowUp" ? 0.05 : -0.05));
      a.flashOsd(`Volume ${Math.round(nv * 100)}%`);
    };

    const onSpaceDown = (e: KeyboardEvent) => {
      e.preventDefault();
      if (e.repeat || spaceDown) return;
      spaceDown = true;
      spaceTimer.start(() => actionsRef.current.beginHold("space"), HOLD_MS);
    };

    const onKeyDown = (e: KeyboardEvent) => {
      const a = actionsRef.current;
      if (handleHistoryKey(e, a) || e.altKey || isTyping(e.target)) return;
      if (e.code === "Space") {
        if (ownsSpaceKey(e.target)) return;
        if (a.playbackDisabled) {
          e.preventDefault();
          return;
        }
        onSpaceDown(e);
        return;
      }
      const arrow = e.code.startsWith("Arrow") && !ownsArrowKeys(e.target);
      if (arrow && (e.code === "ArrowLeft" || e.code === "ArrowRight")) {
        e.preventDefault();
        if (a.playbackDisabled) return;
        seekArrow(e, a);
        return;
      }
      if (arrow) {
        e.preventDefault();
        nudgeVolume(e, a);
        return;
      }
      handleCommandKey(e, a);
    };

    const onKeyUp = (e: KeyboardEvent) => {
      if (e.code !== "Space" || !spaceDown) return;
      e.preventDefault();
      spaceDown = false;
      const a = actionsRef.current;
      if (spaceTimer.cancel()) a.togglePlay();
      else if (a.holdSource() === "space") a.endHold();
    };

    const onBlur = () => {
      spaceDown = false;
      spaceTimer.cancel();
      actionsRef.current.endHold();
    };

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
      spaceTimer.cancel();
    };
  }, [spaceTimer]);
}
