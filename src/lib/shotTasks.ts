import { useSyncExternalStore } from "react";
import { errorText } from "./dom";
import { copyScreenshot, ocrScreenshot } from "./shotActions";
import type { ReaperProject, ScreenshotProject } from "./types";

/** What a screenshot in the library is doing: copying, reading its text, or just copied. */
export type ShotTaskState = "copy" | "ocr" | "done" | null;

const DONE_MS = 1400;
const states = new Map<string, ShotTaskState>();
const doneTimers = new Map<string, number>();
const listeners = new Set<() => void>();

function set(id: string, state: ShotTaskState) {
  if (state === null) states.delete(id);
  else states.set(id, state);
  for (const fn of listeners) fn();
}

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

export function shotTaskOf(id: string): ShotTaskState {
  return states.get(id) ?? null;
}

/** The task a screenshot is running, shared by its card buttons and its right-click menu. */
export function useShotTask(id: string): ShotTaskState {
  return useSyncExternalStore(
    subscribe,
    () => shotTaskOf(id),
    () => null,
  );
}

export function isShotBusy(id: string): boolean {
  const s = shotTaskOf(id);
  return s === "copy" || s === "ocr";
}

type Toast = (text: string, opts?: { error?: boolean }) => void;

export async function copyShotImage(project: ScreenshotProject, toast: Toast): Promise<void> {
  if (isShotBusy(project.id)) return;
  window.clearTimeout(doneTimers.get(project.id));
  set(project.id, "copy");
  try {
    const res = await copyScreenshot(project);
    if (!res.copied) throw new Error("Clipboard unavailable");
    set(project.id, "done");
    doneTimers.set(
      project.id,
      window.setTimeout(() => {
        if (shotTaskOf(project.id) === "done") set(project.id, null);
      }, DONE_MS),
    );
    toast("Copied the image. Paste it anywhere.");
  } catch (err) {
    set(project.id, null);
    toast(errorText(err, "Couldn’t copy the screenshot. Try again."), { error: true });
  }
}

export async function copyShotText(
  project: ScreenshotProject,
  onUpdate: (p: ReaperProject) => void,
  toast: Toast,
): Promise<void> {
  if (isShotBusy(project.id)) return;
  if (!project.image_path) {
    toast("Text recognition runs on captured screenshots", { error: true });
    return;
  }
  set(project.id, "ocr");
  try {
    const res = await ocrScreenshot(project);
    if (!res.text) {
      toast("No text found in this shot");
      return;
    }
    if (res.text !== project.ocr_text) onUpdate({ ...project, ocr_text: res.text });
    toast(`Copied ${res.text.length.toLocaleString()} characters of text`);
  } catch (err) {
    toast(errorText(err, "Couldn’t copy the text. Try again."), { error: true });
  } finally {
    if (shotTaskOf(project.id) === "ocr") set(project.id, null);
  }
}
