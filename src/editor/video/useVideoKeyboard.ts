import { useEffect, useRef } from "react";
import { useTimeout } from "../../hooks/useTimeout";
import { scopeMayEdit, shortcutMayAct, spacePlays, stepOut } from "../../lib/keyScope";
import { commandFor, type VideoKeyActions } from "./bindings";
import { HOLD_MS, SKIP_MS } from "./constants";

export type { VideoKeyActions } from "./bindings";

const ARROW_REPEAT_MS = 160;
const SEEK_RUN_MS = 1000;

/** Where the editor's selection lives: Delete and Duplicate act only from these panels. */
export const EDIT_SCOPES = ["timeline", "stage"] as const;

function handleHistoryKey(e: KeyboardEvent, a: VideoKeyActions): boolean {
  if (!(e.ctrlKey || e.metaKey) || e.altKey) return false;
  if (e.code === "KeyD" && !e.shiftKey) {
    if (scopeMayEdit(e.target, EDIT_SCOPES) && !e.repeat && a.duplicateSelected())
      e.preventDefault();
    return true;
  }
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

const ARROW_OWNERS =
  '[role="radiogroup"], [role="tablist"], [role="slider"], [role="menu"], [role="listbox"], [data-slot="toggle-group"], [data-arrow-keys]';

export function ownsArrowKeys(target: EventTarget | null): boolean {
  return Boolean((target as HTMLElement | null)?.closest?.(ARROW_OWNERS));
}

function handleCommandKey(e: KeyboardEvent, a: VideoKeyActions) {
  if (e.repeat) return;
  const command = commandFor(e);
  if (command) {
    e.preventDefault();
    command(e, a);
    return;
  }
  if (e.code === "Delete" || e.code === "Backspace") {
    if (scopeMayEdit(e.target, EDIT_SCOPES) && a.deleteSelected()) e.preventDefault();
    return;
  }
  if (e.code === "Escape" && !document.fullscreenElement && !a.escape()) stepOut(e.target);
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
      if (!shortcutMayAct(e)) return;
      if (handleHistoryKey(e, a) || e.altKey) return;
      if (e.code === "F12" && e.shiftKey) {
        e.preventDefault();
        if (!e.repeat) a.toggleStats();
        return;
      }
      if (e.code === "Backslash") {
        e.preventDefault();
        a.compare(true);
        return;
      }
      if (e.code === "Space") {
        if (!spacePlays(e.target)) return;
        onSpaceDown(e);
        return;
      }
      const arrow = e.code.startsWith("Arrow") && !ownsArrowKeys(e.target);
      if (arrow && (e.code === "ArrowLeft" || e.code === "ArrowRight")) {
        e.preventDefault();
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
      if (e.code === "Backslash") actionsRef.current.compare(false);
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
      actionsRef.current.compare(false);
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
