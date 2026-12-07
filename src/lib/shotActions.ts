import {
  encodeShotPng,
  loadShotSource,
  prepareShot,
  renderShotComposite,
  type ShotSource,
} from "../editor/shotRender";
import { exportPngBlob, mediaUrl, ocrImageRemote } from "./bridge";
import type { ScreenshotProject } from "./types";

export function safeFileName(title: string, fallback: string): string {
  return (
    title
      .replace(/[^\w.-]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 60) || fallback
  );
}

export async function composeScreenshotPng(project: ScreenshotProject): Promise<Blob> {
  const src = mediaUrl(project.image_path);
  const source = src
    ? await loadShotSource(src).catch(() => {
        throw new Error("Couldn’t load that screenshot");
      })
    : null;
  try {
    return await encodeShotPng(await prepareShot(project, source));
  } finally {
    if (source instanceof ImageBitmap) source.close();
  }
}

export async function copyScreenshot(
  project: ScreenshotProject,
): Promise<{ copied: boolean; path?: string }> {
  const png = await composeScreenshotPng(project);
  return exportPngBlob(png, `${safeFileName(project.title, project.id)}.png`, true);
}

export function hasRedactions(project: Pick<ScreenshotProject, "annotations">): boolean {
  return project.annotations.some((a) => a.kind === "blur");
}

/**
 * The file that stands for this shot outside the app (drag-out). A redacted shot only ever
 * hands out its exported picture, which is cleared whenever its redactions change.
 */
export function shotFilePath(project: ScreenshotProject): string | null {
  if (hasRedactions(project)) return project.picture_path || null;
  return project.picture_path || project.image_path || null;
}

function blobDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.addEventListener("load", () => resolve(String(reader.result)), { once: true });
    reader.addEventListener("error", () => reject(reader.error), { once: true });
    reader.readAsDataURL(blob);
  });
}

/** Text recognition that never reads a redacted pixel: redacted or cropped shots send the composite. */
export async function ocrScreenshot(
  project: ScreenshotProject,
  loaded: ShotSource | null = null,
  copy = false,
): Promise<{ text: string; copied: boolean }> {
  const cropped = (project.crop?.zoom ?? 1) > 1.001;
  if (!hasRedactions(project) && !cropped) return ocrImageRemote(project.image_path, copy);
  const src = mediaUrl(project.image_path);
  if (!loaded && !src) throw new Error("Couldn’t load that screenshot");
  const source = loaded ?? (await loadShotSource(src ?? ""));
  try {
    const bare = { ...project, frame: { ...project.frame, padding: 0, radius: 0, shadow: 0 } };
    const canvas = document.createElement("canvas");
    renderShotComposite(canvas, await prepareShot(bare, source), { marks: false });
    const png = await new Promise<Blob>((resolve, reject) =>
      canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("PNG encode failed"))), "image/png"),
    );
    return await ocrImageRemote(project.image_path, copy, await blobDataUrl(png));
  } finally {
    if (!loaded && source instanceof ImageBitmap) source.close();
  }
}

export function matchesQuery(
  project: { title: string; kind: string; ocr_text?: string | null },
  query: string,
): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if (project.title.toLowerCase().includes(q)) return true;
  return project.kind === "screenshot" && Boolean(project.ocr_text?.toLowerCase().includes(q));
}
