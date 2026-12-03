import type { RevealFolder } from "./bridge";
import { isSampleProject } from "./presets";
import type { ReaperProject } from "./types";

export type LibrarySpace = "video" | "screenshot" | "exports";

export const LIBRARY_FOLDERS: Record<
  LibrarySpace,
  { path: string; title: string; folder: RevealFolder }
> = {
  video: { path: "~/Videos/Reaper", title: "Exports save to ~/Videos/Reaper", folder: "exports" },
  screenshot: {
    path: "~/Pictures/Screenshots",
    title: "Screenshots save to ~/Pictures/Screenshots",
    folder: "screenshots",
  },
  exports: {
    path: "~/Videos/Reaper",
    title: "Exported videos and files in ~/Videos/Reaper",
    folder: "exports",
  },
};

export interface FolderTarget {
  folder: RevealFolder;
  path: string | null;
}

export function fileName(path: string | null | undefined): string {
  if (!path) return "";
  return path.split("/").pop() || path;
}

export function isAbsolutePath(path: string | null | undefined): path is string {
  return typeof path === "string" && path.startsWith("/") && !path.includes("\0");
}

export function revealPathOf(project: ReaperProject): string | null {
  if (isSampleProject(project)) return null;
  const path =
    project.kind === "video" ? project.video_path : project.picture_path || project.image_path;
  return isAbsolutePath(path) ? path : null;
}

function latestPicturePath(projects: readonly ReaperProject[]): string | null {
  for (const p of projects) {
    if (p.kind === "screenshot" && isAbsolutePath(p.picture_path)) return p.picture_path;
  }
  return null;
}

export function folderRevealTarget(
  space: LibrarySpace,
  projects: readonly ReaperProject[],
  lastExportPath: string | null,
): FolderTarget {
  const { folder } = LIBRARY_FOLDERS[space];
  if (space === "video" || space === "exports")
    return { folder, path: isAbsolutePath(lastExportPath) ? lastExportPath : null };
  return { folder, path: latestPicturePath(projects) };
}

export function exportSummary(res: { output_path: string; size_bytes: number }): string {
  const mb = (Math.max(0, res.size_bytes) / (1024 * 1024)).toFixed(1);
  return `Exported ${fileName(res.output_path) || "video"} · ${mb} MB`;
}
