import { useCallback, useEffect, useState } from "react";
import { BridgeHttpError, deleteProjectRemote, saveProjectRemote } from "../lib/bridge";
import { duplicateOf, newProjectId } from "../lib/projectCopy";
import { plural } from "../lib/time";
import { activeFormat, DEFAULT_EXPORT_PRESET, exportOptionsFor } from "../editor/video/constants";
import { effectiveWatermark } from "../lib/watermark";
import { errorText } from "../lib/dom";
import { latestExportPath } from "../lib/exportJobs";
import { exportQueue, setExportFlush } from "../lib/exportQueueInstance";
import { useExportJobs } from "./useExportJobs";
import { isAbsolutePath } from "../lib/files";
import { readRawPref, writeRawPref } from "../lib/prefs";
import type { FlushOptions } from "../lib/saveQueue";
import { isSampleProject } from "../lib/presets";
import type { ExportPreset, ReaperProject } from "../lib/types";
import type { PendingDelete, StudioLibrary } from "./useStudioLibrary";
import type { ShowToast } from "./useToast";

const UNDO_MS = 5000;
const LAST_EXPORT_KEY = "reaper:last-export";
const isPathPref = (v: unknown): v is string => typeof v === "string" && isAbsolutePath(v);

interface ActionDeps {
  library: StudioLibrary;
  showToast: ShowToast;
  dismissToast: () => void;
}

export function restoreAt<T extends { id: string }>(list: T[], item: T, index: number): T[] {
  const copy = list.filter((p) => p.id !== item.id);
  copy.splice(Math.max(0, Math.min(index, copy.length)), 0, item);
  return copy;
}

/** Puts every removed item back where it was, lowest index first so the indices hold. */
export function restoreAll<T extends { id: string }>(
  list: T[],
  items: readonly { project: T; index: number }[],
): T[] {
  return items
    .toSorted((a, b) => a.index - b.index)
    .reduce((acc, { project, index }) => restoreAt(acc, project, index), list);
}

function deletedText(items: readonly { project: ReaperProject }[]): string {
  const [only] = items;
  if (items.length === 1 && only) return `Deleted “${only.project.title || "Untitled"}”`;
  const videos = items.filter((i) => i.project.kind === "video").length;
  const noun = videos === items.length ? "recording" : videos === 0 ? "screenshot" : "item";
  return `Deleted ${plural(items.length, noun)}`;
}

export function useProjectActions({ library, showToast, dismissToast }: ActionDeps) {
  const { queue, pendingDeleteRef, setProjects, setActiveId, projects } = library;
  const [storedExportPath] = useState<string | null>(
    () => readRawPref(LAST_EXPORT_KEY, isPathPref, "") || null,
  );
  const jobs = useExportJobs();
  const lastExportPath = latestExportPath(jobs) ?? storedExportPath;

  useEffect(() => {
    if (lastExportPath) writeRawPref(LAST_EXPORT_KEY, lastExportPath);
  }, [lastExportPath]);

  const flushSave = useCallback(
    async function attemptFlush(id: string, opts: FlushOptions = {}): Promise<number | undefined> {
      try {
        return await queue.flush(id);
      } catch (err) {
        const conflict = err instanceof BridgeHttpError && err.status === 409;
        if (conflict && typeof err.currentRevision === "number")
          queue.setRevision(id, err.currentRevision);
        if (opts.quiet) throw err;
        showToast(
          conflict
            ? "Project changed on disk — retry to overwrite"
            : errorText(err, "Couldn’t save your changes. Try again."),
          {
            error: true,
            action: { label: "Retry", run: () => void attemptFlush(id).catch(() => undefined) },
          },
        );
        throw err;
      }
    },
    [queue, showToast],
  );

  const commitPendingDelete = useCallback(
    (keepalive = false) => {
      const pd = pendingDeleteRef.current;
      if (!pd) return;
      window.clearTimeout(pd.timer);
      pendingDeleteRef.current = null;
      for (const { project } of pd.items) {
        if (isSampleProject(project)) continue;
        queue.cancel(project.id);
        const remove = () => deleteProjectRemote(project.id, { keepalive });
        const run = keepalive ? remove() : queue.settle(project.id).then(remove);
        void run.catch((err) => {
          if (!keepalive)
            showToast(errorText(err, "Couldn’t delete it. Try again."), { error: true });
        });
      }
    },
    [pendingDeleteRef, queue, showToast],
  );

  useEffect(() => {
    const onHide = () => {
      void queue.flushAll({ keepalive: true });
      commitPendingDelete(true);
    };
    window.addEventListener("pagehide", onHide);
    window.addEventListener("beforeunload", onHide);
    return () => {
      window.removeEventListener("pagehide", onHide);
      window.removeEventListener("beforeunload", onHide);
    };
  }, [queue, commitPendingDelete]);

  const updateProject = useCallback(
    (next: ReaperProject) => {
      if (typeof next.revision === "number") {
        const curRev = queue.revision(next.id);
        if (curRev === undefined || next.revision > curRev) {
          queue.setRevision(next.id, next.revision);
        }
      }
      setProjects((prev) => prev.map((p) => (p.id === next.id ? next : p)));
      if (!isSampleProject(next)) queue.schedule(next);
    },
    [queue, setProjects],
  );

  useEffect(() => setExportFlush((id) => flushSave(id)), [flushSave]);

  const exportProject = async (id: string, preset: ExportPreset = DEFAULT_EXPORT_PRESET) => {
    const p = projects.find((item) => item.id === id);
    if (p?.kind !== "video") return;
    if (isSampleProject(p)) {
      showToast("Samples can’t be exported. Record a clip first.");
      return;
    }
    try {
      await exportQueue().enqueue({
        projectId: id,
        title: p.title,
        preset,
        options: exportOptionsFor(
          preset,
          p.fps,
          activeFormat(p.format, p.frame.aspect),
          effectiveWatermark(p),
        ),
      });
    } catch (err) {
      showToast(errorText(err, "Couldn’t start the export. Try again."), { error: true });
    }
  };

  const undoDelete = (pending: PendingDelete) => {
    const pd = pendingDeleteRef.current;
    if (pd !== pending) return;
    window.clearTimeout(pd.timer);
    pendingDeleteRef.current = null;
    setProjects((prev) => restoreAll(prev, pd.items));
    dismissToast();
  };

  /** Removes the projects at once and deletes them from disk after the Undo window. */
  const deleteProjects = (ids: readonly string[]) => {
    commitPendingDelete();
    const wanted = new Set(ids);
    const items = projects.flatMap((project, index) =>
      wanted.has(project.id) ? [{ project, index }] : [],
    );
    if (items.length === 0) return;
    setProjects((prev) => prev.filter((p) => !wanted.has(p.id)));
    setActiveId((cur) => (cur && wanted.has(cur) ? null : cur));
    const timer = window.setTimeout(() => commitPendingDelete(), UNDO_MS);
    const pending: PendingDelete = { items, timer };
    pendingDeleteRef.current = pending;
    showToast(deletedText(items), {
      ms: UNDO_MS,
      action: { label: "Undo", run: () => undoDelete(pending) },
    });
  };

  const deleteProject = (id: string) => deleteProjects([id]);

  const renameProject = (id: string, title: string) => {
    const p = projects.find((item) => item.id === id);
    const next = title.trim();
    if (!p || !next || next === p.title) return;
    updateProject({ ...p, title: next });
  };

  const duplicateProject = async (id: string) => {
    const p = projects.find((item) => item.id === id);
    if (!p) return;
    if (isSampleProject(p)) {
      showToast("Samples can’t be duplicated. Record or capture one first.");
      return;
    }
    const copy = duplicateOf(p, newProjectId(), projects);
    try {
      await queue.settle(p.id);
      const saved = await saveProjectRemote(copy);
      if (typeof saved.revision === "number") queue.setRevision(saved.id, saved.revision);
      setProjects((prev) => {
        const at = prev.findIndex((item) => item.id === id);
        const next = prev.filter((item) => item.id !== saved.id);
        next.splice(at < 0 ? 0 : at + 1, 0, saved);
        return next;
      });
      showToast(`Duplicated as “${saved.title}”`, {
        action: { label: "Open", run: () => setActiveId(saved.id) },
      });
    } catch (err) {
      showToast(errorText(err, "Couldn’t duplicate it. Try again."), { error: true });
    }
  };

  const addCapture = useCallback(
    (project: ReaperProject) => {
      if (typeof project.revision === "number") queue.setRevision(project.id, project.revision);
      setProjects((prev) => [project, ...prev.filter((p) => p.id !== project.id)]);
      setActiveId(project.id);
    },
    [queue, setActiveId, setProjects],
  );

  const openSample = (id: string, make: () => ReaperProject) => {
    if (!projects.some((p) => p.id === id)) setProjects((prev) => [make(), ...prev]);
    setActiveId(id);
  };

  return {
    lastExportPath,
    flushSave,
    updateProject,
    exportProject,
    deleteProject,
    deleteProjects,
    renameProject,
    duplicateProject: (id: string) => void duplicateProject(id),
    addCapture,
    openSample,
  };
}

export type ProjectActions = ReturnType<typeof useProjectActions>;
