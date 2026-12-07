import { useEffect, useRef } from "react";
import { isActivatable } from "../../lib/dom";
import { scopeMayEdit, shortcutMayAct } from "../../lib/keyScope";
import type { AnnotationTool } from "../../lib/types";
import { toolForKey } from "./constants";

export interface ShotKeyActions {
  undo: () => void;
  redo: () => void;
  copyAndClose: () => void;
  deleteSelected: () => boolean;
  duplicateSelected: () => boolean;
  nudgeSelected: (dxPx: number, dyPx: number) => boolean;
  escape: () => void;
  selectTool: (tool: AnnotationTool) => void;
}

function handleModifierKey(e: KeyboardEvent, a: ShotKeyActions): boolean {
  if (!(e.ctrlKey || e.metaKey) || e.altKey) return Boolean(e.ctrlKey || e.metaKey || e.altKey);
  const key = e.key.toLowerCase();
  if (key === "z") {
    e.preventDefault();
    if (e.shiftKey) a.redo();
    else a.undo();
  } else if (key === "y") {
    e.preventDefault();
    a.redo();
  } else if (key === "d") {
    if (a.duplicateSelected()) e.preventDefault();
  }
  return true;
}

/** Where the screenshot editor's selected mark lives; Delete acts only from here. */
const SHOT_EDIT_SCOPES = ["stage"] as const;

const ARROW_STEPS: Record<string, readonly [number, number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

function handlePlainKey(e: KeyboardEvent, a: ShotKeyActions) {
  if (e.key === "Enter") {
    if (e.repeat || isActivatable(e.target)) return;
    e.preventDefault();
    a.copyAndClose();
    return;
  }
  if (e.key === "Delete" || e.key === "Backspace") {
    if (scopeMayEdit(e.target, SHOT_EDIT_SCOPES) && a.deleteSelected()) e.preventDefault();
    return;
  }
  const arrow = ARROW_STEPS[e.key];
  if (arrow) {
    const step = e.shiftKey ? 10 : 2;
    if (a.nudgeSelected(arrow[0] * step, arrow[1] * step)) e.preventDefault();
    return;
  }
  if (e.key === "Escape") {
    a.escape();
    return;
  }
  const tool = toolForKey(e.key);
  if (tool && !e.repeat) {
    e.preventDefault();
    a.selectTool(tool);
  }
}

export function useShotKeyboard(actions: ShotKeyActions) {
  const actionsRef = useRef(actions);

  useEffect(() => {
    actionsRef.current = actions;
  });

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!shortcutMayAct(e)) return;
      const a = actionsRef.current;
      if (handleModifierKey(e, a)) return;
      handlePlainKey(e, a);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
}
