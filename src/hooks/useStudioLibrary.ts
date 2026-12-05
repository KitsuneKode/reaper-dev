import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  bridgeHealth,
  BridgeHttpError,
  fetchCapabilities,
  fetchProjectTelemetry,
  fetchStudioSync,
  listProjectsRemote,
  saveProjectRemote,
} from "../lib/bridge";
import { createStudioSync, mergeCatalog } from "../lib/catalogSync";
import { errorText } from "../lib/dom";
import { initialDemoProjects, isSampleProject, normalizeProject } from "../lib/presets";
import { createSaveQueue } from "../lib/saveQueue";
import type { CaptureCapabilities, ReaperProject } from "../lib/types";
import type { ShowToast } from "./useToast";

const SAVE_DEBOUNCE_MS = 400;
const SYNC_POLL_MS = 1200;

export const OFFLINE_CAPABILITIES: CaptureCapabilities = {
  has_grim: false,
  has_slurp: false,
  has_gsr: false,
  has_ffmpeg: false,
  has_wl_copy: false,
  has_nvenc: false,
  has_av1: false,
  monitors: [],
  bridge_connected: false,
};

/** Projects removed from the list and waiting out their Undo before the engine deletes them. */
export interface PendingDelete {
  items: { project: ReaperProject; index: number }[];
  timer: number;
}

interface LibraryDeps {
  enabled: boolean;
  showToast: ShowToast;
  refreshStatus: () => void;
}

function readUrlProject(): string | null {
  return new URLSearchParams(window.location.search).get("project");
}

function syncUrlProject(activeId: string | null) {
  const url = new URL(window.location.href);
  if (activeId) url.searchParams.set("project", activeId);
  else url.searchParams.delete("project");
  const next = `${url.pathname}${url.search}${url.hash}`;
  const cur = `${window.location.pathname}${window.location.search}${window.location.hash}`;
  if (next === cur) return;
  try {
    window.history.replaceState(null, "", next);
  } catch {
    return;
  }
}

function wantsTelemetry(p: ReaperProject | null): boolean {
  return p?.kind === "video" && !p.demo_mode && Boolean(p.telemetry_path);
}

export function useStudioLibrary({ enabled, showToast, refreshStatus }: LibraryDeps) {
  const [projects, setProjects] = useState<ReaperProject[]>(initialDemoProjects);
  const [initialProject] = useState(readUrlProject);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [capabilities, setCapabilities] = useState<CaptureCapabilities>(OFFLINE_CAPABILITIES);
  const [checkingEngine, setCheckingEngine] = useState(false);
  const projectsRef = useRef(projects);
  const urlReadyRef = useRef(!initialProject);
  const pendingDeleteRef = useRef<PendingDelete | null>(null);
  const telemetryLoadedRef = useRef(new Set<string>());
  const telemetryInFlightRef = useRef(new Set<string>());

  useEffect(() => {
    projectsRef.current = projects;
  }, [projects]);

  const queue = useMemo(
    () =>
      createSaveQueue<ReaperProject>({
        debounceMs: SAVE_DEBOUNCE_MS,
        save: async (p, opts) => {
          try {
            return await saveProjectRemote(p, opts);
          } catch (err) {
            if (
              err instanceof BridgeHttpError &&
              err.status === 409 &&
              typeof err.currentRevision === "number"
            ) {
              // Background derivatives (proxy/peaks/poster/mix) bump revision on disk;
              // the bridge preserves server-owned fields on client save, so rebase once cleanly.
              return saveProjectRemote(p, {
                ...opts,
                expectedRevision: err.currentRevision,
              });
            }
            throw err;
          }
        },
        onSaved: (id, revision) => {
          if (typeof revision !== "number") return;
          setProjects((prev) =>
            prev.map((item) => (item.id === id ? { ...item, revision } : item)),
          );
        },
        onError: (_id, err) => {
          showToast(
            errorText(err, "Couldn’t autosave your changes. Check that the engine is running."),
            { error: true },
          );
        },
      }),
    [showToast],
  );

  const refreshCatalog = useCallback(
    async (openProjectId: string | null) => {
      const disk = (await listProjectsRemote()).map(normalizeProject);
      for (const p of disk) {
        if (typeof p.revision === "number" && !queue.isDirty(p.id))
          queue.setRevision(p.id, p.revision);
      }
      const pending = pendingDeleteRef.current;
      const hiddenIds = new Set(pending ? pending.items.map((i) => i.project.id) : []);
      setProjects((prev) =>
        mergeCatalog(prev, disk, { isDirty: queue.isDirty, isSample: isSampleProject, hiddenIds }),
      );
      if (openProjectId && disk.some((p) => p.id === openProjectId)) setActiveId(openProjectId);
    },
    [queue],
  );

  useEffect(() => {
    if (!enabled) return;
    let syncFailing = false;
    const studioSync = createStudioSync({
      fetchSync: fetchStudioSync,
      refresh: async (open) => {
        await refreshCatalog(open);
        refreshStatus();
      },
      onError: (err) => {
        if (syncFailing) return;
        syncFailing = true;
        showToast(
          errorText(err, "Couldn’t refresh your library. Check that the engine is running."),
          { error: true },
        );
      },
      onRecovered: () => {
        syncFailing = false;
      },
    });
    void fetchCapabilities().then(setCapabilities);
    void studioSync.start(initialProject).finally(() => {
      urlReadyRef.current = true;
      if (initialProject && projectsRef.current.some((p) => p.id === initialProject)) {
        setActiveId((cur) => cur ?? initialProject);
      }
    });
    const poll = () => {
      if (document.visibilityState === "hidden") return;
      void studioSync.poll();
    };
    const timer = window.setInterval(poll, SYNC_POLL_MS);
    window.addEventListener("focus", poll);
    document.addEventListener("visibilitychange", poll);
    const stopReconnect = bridgeHealth.onReconnect(() => {
      void fetchCapabilities().then(setCapabilities);
      void refreshCatalog(null).catch(() => undefined);
    });
    return () => {
      stopReconnect();
      window.clearInterval(timer);
      window.removeEventListener("focus", poll);
      document.removeEventListener("visibilitychange", poll);
    };
  }, [enabled, initialProject, refreshCatalog, refreshStatus, showToast]);

  useEffect(() => {
    if (!enabled || (!activeId && !urlReadyRef.current)) return;
    syncUrlProject(activeId);
  }, [activeId, enabled]);

  const retryEngine = useCallback(async () => {
    setCheckingEngine(true);
    try {
      const next = await fetchCapabilities();
      setCapabilities(next);
      if (next.bridge_connected) await refreshCatalog(null);
      else showToast("The engine is still starting. Give it a moment and try again.");
    } catch {
      showToast("The engine is still starting. Give it a moment and try again.");
    } finally {
      setCheckingEngine(false);
    }
  }, [refreshCatalog, showToast]);

  const bridgeConnected = capabilities.bridge_connected;
  useEffect(() => {
    if (!enabled || bridgeConnected) return;
    const onFocus = () => {
      void fetchCapabilities().then(setCapabilities);
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [enabled, bridgeConnected]);

  const activeProject = projects.find((p) => p.id === activeId) ?? null;
  const hasTelemetryPath = wantsTelemetry(activeProject);
  const hasTelemetry = activeProject?.kind === "video" && Boolean(activeProject.telemetry);

  useEffect(() => {
    const inFlight = telemetryInFlightRef.current;
    if (!activeId || !hasTelemetryPath || hasTelemetry) return;
    if (telemetryLoadedRef.current.has(activeId) || inFlight.has(activeId)) return;
    const id = activeId;
    inFlight.add(id);
    let cancelled = false;
    void fetchProjectTelemetry(id).then((telemetry) => {
      inFlight.delete(id);
      if (cancelled || !telemetry) return;
      telemetryLoadedRef.current.add(id);
      setProjects((prev) =>
        prev.map((item) =>
          item.id === id && item.kind === "video" ? { ...item, telemetry } : item,
        ),
      );
    });
    return () => {
      cancelled = true;
      inFlight.delete(id);
    };
  }, [activeId, hasTelemetryPath, hasTelemetry]);

  return {
    projects,
    setProjects,
    activeId,
    activeProject,
    setActiveId,
    capabilities,
    checkingEngine,
    retryEngine,
    queue,
    pendingDeleteRef,
  };
}

export type StudioLibrary = ReturnType<typeof useStudioLibrary>;
