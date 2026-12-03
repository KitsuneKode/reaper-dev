import { useCallback, useEffect, useState } from "react";
import {
  BridgeHttpError,
  deleteProjectRemote,
  exportVideoRemote,
  revealInFiles,
} from "../lib/bridge";
import { DEFAULT_EXPORT_PRESET, exportOptionsFor } from "../editor/video/constants";
import { errorText } from "../lib/dom";
import { exportSummary, isAbsolutePath } from "../lib/files";
import { readRawPref, writeRawPref } from "../lib/prefs";
import { isSampleProject } from "../lib/presets";
import type { ExportPreset, ReaperProject } from "../lib/types";
import type { StudioLibrary } from "./useStudioLibrary";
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

export function useProjectActions({ library, showToast, dismissToast }: ActionDeps) {
  const { queue, pendingDeleteRef, setProjects, setActiveId, projects, capabilities } = library;
  const [lastExportPath, setLastExportPath] = useState<string | null>(
    () => readRawPref(LAST_EXPORT_KEY, isPathPref, "") || null,
  );

  useEffect(() => {
    if (lastExportPath) writeRawPref(LAST_EXPORT_KEY, lastExportPath);
  }, [lastExportPath]);

  const rememberExport = useCallback((path: string) => {
    if (isAbsolutePath(path)) setLastExportPath(path);
  }, []);

  const flushSave = useCallback(
    async function attemptFlush(id: string): Promise<number | undefined> {
      try {
        return await queue.flush(id);
      } catch (err) {
        const conflict = err instanceof BridgeHttpError && err.status === 409;
        if (conflict && typeof err.currentRevision === "number")
          queue.setRevision(id, err.currentRevision);
        showToast(
          conflict
            ? "Project changed on disk — retry to overwrite"
            : errorText(err, "Couldn’t save changes"),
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
      if (isSampleProject(pd.project)) return;
      queue.cancel(pd.project.id);
      const remove = () => deleteProjectRemote(pd.project.id, { keepalive });
      const run = keepalive ? remove() : queue.settle(pd.project.id).then(remove);
      void run.catch((err) => {
        if (!keepalive) showToast(errorText(err, "Couldn’t delete that capture"), { error: true });
      });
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

  const revealExport = useCallback(
    (path: string) =>
      void revealInFiles(path).catch((err) =>
        showToast(errorText(err, "Couldn’t open the folder"), { error: true }),
      ),
    [showToast],
  );

  const exportProject = async (id: string, preset: ExportPreset = DEFAULT_EXPORT_PRESET) => {
    const p = projects.find((item) => item.id === id);
    if (p?.kind !== "video") return;
    if (isSampleProject(p)) {
      showToast("Samples can’t be exported. Record a clip first.");
      return;
    }
    showToast(`Exporting “${p.title || "Untitled"}”…`, { ms: 60_000 });
    try {
      const rev = await flushSave(id);
      const res = await exportVideoRemote(id, exportOptionsFor(preset, p.fps), rev);
      rememberExport(res.output_path);
      const action = capabilities.bridge_connected
        ? { label: "Show in Files", run: () => revealExport(res.output_path) }
        : undefined;
      showToast(exportSummary(res), { action });
    } catch (err) {
      showToast(errorText(err, "Export failed"), { error: true });
    }
  };

  const undoDelete = (id: string) => {
    const pd = pendingDeleteRef.current;
    if (!pd || pd.project.id !== id) return;
    window.clearTimeout(pd.timer);
    pendingDeleteRef.current = null;
    setProjects((prev) => restoreAt(prev, pd.project, pd.index));
    dismissToast();
  };

  const deleteProject = (id: string) => {
    commitPendingDelete();
    const index = projects.findIndex((p) => p.id === id);
    const project = projects[index];
    if (!project) return;
    setProjects((prev) => prev.filter((p) => p.id !== id));
    setActiveId((cur) => (cur === id ? null : cur));
    const timer = window.setTimeout(() => commitPendingDelete(), UNDO_MS);
    pendingDeleteRef.current = { project, index, timer };
    showToast(`Deleted “${project.title || "Untitled"}”`, {
      ms: UNDO_MS,
      action: { label: "Undo", run: () => undoDelete(id) },
    });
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
    rememberExport,
    flushSave,
    updateProject,
    exportProject,
    deleteProject,
    addCapture,
    openSample,
  };
}

export type ProjectActions = ReturnType<typeof useProjectActions>;
