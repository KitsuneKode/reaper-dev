import type {
  AnalysisReport,
  AudioLoudnessMetrics,
  CameraInventory,
  CaptionCue,
  CaptureCapabilities,
  CaptureSource,
  ExportOptions,
  ExportProgress,
  HyprWindow,
  ReaperProject,
  RecordingStatus,
  ScreenshotProject,
  StudioPreset,
  TelemetrySidecar,
  VideoProject,
} from "./types";

function bridgeBase(): string {
  if (
    typeof window !== "undefined" &&
    window.location.protocol.startsWith("http") &&
    window.location.port !== "1420"
  ) {
    return window.location.origin;
  }
  return "http://127.0.0.1:1421";
}

let devBridgeToken = "";

export function getBridgeToken(): string {
  if (typeof window !== "undefined") {
    const params = new URLSearchParams(window.location.search);
    const fromUrl = params.get("token");
    if (fromUrl) {
      devBridgeToken = fromUrl;
      params.delete("token");
      const clean = `${window.location.pathname}${params.toString() ? `?${params.toString()}` : ""}${window.location.hash}`;
      try {
        window.history.replaceState(null, "", clean);
      } catch {
        // ignore history restrictions
      }
      return devBridgeToken;
    }
  }
  return devBridgeToken;
}

export function mediaUrl(absPath?: string | null): string | null {
  if (!absPath) return null;
  if (
    absPath.startsWith("http://") ||
    absPath.startsWith("https://") ||
    absPath.startsWith("blob:") ||
    absPath.startsWith("data:")
  ) {
    return absPath;
  }
  const base = absPath.split("/").pop();
  if (!base) return null;
  const tok = getBridgeToken();
  const q = tok ? `?token=${encodeURIComponent(tok)}` : "";
  return `${bridgeBase()}/api/media/${encodeURIComponent(base)}${q}`;
}

export class BridgeHttpError extends Error {
  status: number;
  currentRevision?: number;

  constructor(message: string, status: number, currentRevision?: number) {
    super(message);
    this.name = "BridgeHttpError";
    this.status = status;
    this.currentRevision = currentRevision;
  }
}

let reauthInFlight: Promise<boolean> | null = null;

async function tryDesktopReauth(): Promise<boolean> {
  if (typeof window === "undefined") return false;
  const shell = window.reaperShell;
  if (typeof shell?.reauth !== "function") return false;
  if (!reauthInFlight) {
    reauthInFlight = Promise.resolve(shell.reauth())
      .catch(() => false)
      .finally(() => {
        reauthInFlight = null;
      });
  }
  return reauthInFlight;
}

async function httpJson<T>(path: string, init?: RequestInit, retried = false): Promise<T> {
  const tok = getBridgeToken();
  const extraHeaders = init?.headers as Record<string, string> | undefined;
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...(tok ? { "X-Reaper-Token": tok } : undefined),
    ...extraHeaders,
  };
  const res = await fetch(`${bridgeBase()}${path}`, {
    credentials: "include",
    ...init,
    headers,
  });
  if (res.status === 401 && !retried && (await tryDesktopReauth())) {
    return httpJson<T>(path, init, true);
  }
  if (!res.ok) {
    const err = (await res.json().catch(() => ({ error: res.statusText }))) as {
      error?: string;
      current_revision?: number;
    };
    throw new BridgeHttpError(err.error || res.statusText, res.status, err.current_revision);
  }
  return res.json() as Promise<T>;
}

export async function fetchCapabilities(): Promise<CaptureCapabilities> {
  try {
    return await httpJson<CaptureCapabilities>("/api/capabilities");
  } catch {
    return {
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
  }
}

export async function fetchWindows(): Promise<HyprWindow[]> {
  try {
    return await httpJson<HyprWindow[]>("/api/windows");
  } catch {
    return [];
  }
}

export async function fetchCameras(): Promise<CameraInventory> {
  try {
    return await httpJson<CameraInventory>("/api/cameras");
  } catch {
    return {
      devices: [],
      has_v4l2loopback: false,
      has_usbmuxd: false,
      iphone_bridge_hint: "Run `reaper iphone-cam --status` to inspect connected cameras.",
    };
  }
}

const PEAKS_BUSY_RETRIES = 2;
const PEAKS_BUSY_WAIT_MS = 1000;

export async function fetchProjectPeaks(
  projectId: string,
  retries = PEAKS_BUSY_RETRIES,
): Promise<number[] | null> {
  try {
    return await httpJson<number[] | null>(`/api/projects/${encodeURIComponent(projectId)}/peaks`);
  } catch (err) {
    if (retries <= 0 || !(err instanceof BridgeHttpError) || err.status !== 503) return null;
    await new Promise((resolve) => window.setTimeout(resolve, PEAKS_BUSY_WAIT_MS));
    return fetchProjectPeaks(projectId, retries - 1);
  }
}

export async function fetchProjectTelemetry(projectId: string): Promise<TelemetrySidecar | null> {
  try {
    return await httpJson<TelemetrySidecar | null>(
      `/api/projects/${encodeURIComponent(projectId)}/telemetry`,
    );
  } catch {
    return null;
  }
}

export async function renderAudioMixRemote(
  projectId: string,
  config: import("./types").AudioMixConfig,
): Promise<{
  preview_audio_path: string | null;
  lufs: number | null;
  loudness?: AudioLoudnessMetrics | null;
  revision?: number;
}> {
  return httpJson(`/api/projects/${encodeURIComponent(projectId)}/audio-mix`, {
    method: "POST",
    body: JSON.stringify(config),
  });
}

export async function listStudioPresets(): Promise<StudioPreset[]> {
  try {
    return await httpJson<StudioPreset[]>("/api/presets");
  } catch {
    return [];
  }
}

export async function saveStudioPreset(preset: StudioPreset): Promise<StudioPreset> {
  return httpJson<StudioPreset>("/api/presets", {
    method: "POST",
    body: JSON.stringify(preset),
  });
}

export async function deleteStudioPreset(id: string): Promise<{ deleted: boolean }> {
  return httpJson<{ deleted: boolean }>(`/api/presets/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export async function analyzeVideoRemote(projectId: string, apply = true): Promise<AnalysisReport> {
  return httpJson<AnalysisReport>(`/api/projects/${encodeURIComponent(projectId)}/analyze`, {
    method: "POST",
    body: JSON.stringify({ apply }),
  });
}

export async function patchVideoRemote(
  projectId: string,
  patch: Record<string, unknown>,
): Promise<VideoProject> {
  return httpJson<VideoProject>(`/api/projects/${encodeURIComponent(projectId)}/patch`, {
    method: "POST",
    body: JSON.stringify(patch),
  });
}

export async function fetchStatus(): Promise<RecordingStatus> {
  try {
    return await httpJson<RecordingStatus>("/api/status");
  } catch {
    return {
      recording: false,
      paused: false,
      replay_active: false,
      elapsed_ms: 0,
      fps: 60,
      preset: "sharp",
    };
  }
}

export async function listProjectsRemote(): Promise<ReaperProject[]> {
  return httpJson<ReaperProject[]>("/api/projects");
}

export interface StudioSyncState {
  seq: number;
  open_seq: number;
  open_project: string | null;
}

export async function fetchStudioSync(): Promise<StudioSyncState | null> {
  try {
    return await httpJson<StudioSyncState>("/api/studio/sync");
  } catch {
    return null;
  }
}

export async function deleteProjectRemote(
  id: string,
  opts: { keepalive?: boolean } = {},
): Promise<void> {
  await httpJson(`/api/projects/${encodeURIComponent(id)}`, {
    method: "DELETE",
    keepalive: opts.keepalive,
  });
}

export async function takeScreenshot(
  source: CaptureSource,
  display?: string,
  windowAddress?: string | null,
): Promise<ScreenshotProject> {
  const opts = {
    source,
    display: display || null,
    window_address: windowAddress || null,
    copy_raw: false,
  };
  return httpJson<ScreenshotProject>("/api/screenshot", {
    method: "POST",
    body: JSON.stringify(opts),
  });
}

export async function startRecording(opts: {
  source: CaptureSource;
  fps: number;
  audio: string;
  preset: string;
  display?: string;
  window_address?: string | null;
  track_cursor: boolean;
  auto_zoom: boolean;
  webcam_enabled?: boolean;
}): Promise<RecordingStatus> {
  return httpJson<RecordingStatus>("/api/record/start", {
    method: "POST",
    body: JSON.stringify(opts),
  });
}

export async function stopRecording(): Promise<VideoProject> {
  return httpJson<VideoProject>("/api/record/stop", { method: "POST", body: "{}" });
}

export async function togglePauseRecording(): Promise<RecordingStatus> {
  return httpJson<RecordingStatus>("/api/record/pause", { method: "POST", body: "{}" });
}

export async function startReplayBuffer(opts: {
  seconds: number;
  fps: number;
  audio: string;
  preset: string;
  display?: string;
}): Promise<RecordingStatus> {
  return httpJson<RecordingStatus>("/api/replay/start", {
    method: "POST",
    body: JSON.stringify(opts),
  });
}

export async function saveReplayBuffer(): Promise<{ ok: boolean; dir: string }> {
  return httpJson<{ ok: boolean; dir: string }>("/api/replay/save", {
    method: "POST",
    body: "{}",
  });
}

export async function stopReplayBuffer(): Promise<RecordingStatus> {
  return httpJson<RecordingStatus>("/api/replay/stop", { method: "POST", body: "{}" });
}

export async function saveProjectRemote(
  project: ReaperProject,
  opts: { keepalive?: boolean; expectedRevision?: number } = {},
): Promise<ReaperProject> {
  const payload =
    project.kind === "video" && project.telemetry_path ? { ...project, telemetry: null } : project;
  const body = JSON.stringify(payload);
  const keepalive = Boolean(opts.keepalive) && body.length < 60_000;
  const headers: Record<string, string> = {};
  if (typeof opts.expectedRevision === "number") {
    headers["If-Match"] = `"${opts.expectedRevision}"`;
  }
  return httpJson<ReaperProject>("/api/projects", {
    method: "POST",
    body,
    keepalive,
    headers,
  });
}

export async function ocrImageRemote(
  imagePath: string,
  copy = true,
  dataUrl?: string,
): Promise<{ text: string; copied: boolean }> {
  return httpJson("/api/ocr", {
    method: "POST",
    body: JSON.stringify(dataUrl ? { data_url: dataUrl, copy } : { image_path: imagePath, copy }),
  });
}

export async function exportPng(
  dataUrl: string,
  filename: string,
  copy: boolean,
): Promise<{ path?: string; copied: boolean }> {
  try {
    return await httpJson("/api/export/png", {
      method: "POST",
      body: JSON.stringify({ data_url: dataUrl, filename, copy }),
    });
  } catch (err) {
    if (copy && navigator.clipboard && "ClipboardItem" in window) {
      const dataRes = await fetch(dataUrl);
      if (!dataRes.ok) {
        throw new Error(`PNG decode failed (${dataRes.status})`, { cause: err });
      }
      const blob = await dataRes.blob();
      await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
      return { copied: true };
    }
    if (err instanceof Error) throw err;
    throw new Error("PNG export failed", { cause: err });
  }
}

export async function revealInFiles(path: string): Promise<void> {
  await httpJson<{ ok: boolean }>("/api/reveal", {
    method: "POST",
    body: JSON.stringify({ path }),
  });
}

export interface PickedFile {
  supported: boolean;
  path: string | null;
  error?: string;
}

export async function pickAudioFile(): Promise<PickedFile> {
  try {
    const res = await httpJson<Partial<PickedFile>>("/api/dialog/pick-audio", {
      method: "POST",
      body: "{}",
    });
    return {
      supported: res.supported !== false,
      path: typeof res.path === "string" && res.path ? res.path : null,
    };
  } catch {
    return { supported: false, path: null };
  }
}

export type RevealFolder = "exports" | "screenshots";

export async function revealFolder(folder: RevealFolder): Promise<void> {
  await httpJson<{ ok: boolean }>("/api/reveal", {
    method: "POST",
    body: JSON.stringify({ folder }),
  });
}

export async function exportVideoRemote(
  projectId: string,
  options: ExportOptions,
  expectedRevision?: number,
): Promise<{ output_path: string; size_bytes: number }> {
  return httpJson("/api/export/video", {
    method: "POST",
    body: JSON.stringify({
      project_id: projectId,
      options,
      ...(typeof expectedRevision === "number" ? { expected_revision: expectedRevision } : {}),
    }),
  });
}

export async function cancelVideoExport(): Promise<{ cancelled: boolean }> {
  return httpJson("/api/export/cancel", { method: "POST", body: "{}" });
}

export async function copyExportedFile(path: string): Promise<void> {
  await httpJson<{ ok: boolean }>("/api/clipboard/copy-file", {
    method: "POST",
    body: JSON.stringify({ path }),
  });
}

export interface ExportedFileEntry {
  name: string;
  path: string;
  size_bytes: number;
  modified_ms: number;
  ext: string;
}

export interface ExportsListResponse {
  dir: string;
  files: ExportedFileEntry[];
}

export function exportFileUrl(name: string): string {
  const tok = getBridgeToken();
  const q = tok ? `?token=${encodeURIComponent(tok)}` : "";
  return `${bridgeBase()}/api/exports/file/${encodeURIComponent(name)}${q}`;
}

export async function listExports(): Promise<ExportsListResponse> {
  return httpJson<ExportsListResponse>("/api/exports");
}

export async function deleteExportFile(name: string): Promise<void> {
  await httpJson<{ deleted: boolean }>(`/api/exports/${encodeURIComponent(name)}`, {
    method: "DELETE",
  });
}

export async function fetchCurrentWallpaper(): Promise<{ path: string; source?: string }> {
  return httpJson("/api/wallpaper");
}

export async function pickImageFile(): Promise<PickedFile> {
  const res = await httpJson<Partial<PickedFile>>("/api/dialog/pick-image", {
    method: "POST",
    body: "{}",
  });
  return {
    supported: res.supported !== false,
    path: typeof res.path === "string" && res.path ? res.path : null,
    ...(typeof res.error === "string" && res.error ? { error: res.error } : {}),
  };
}

export interface SttModelEntry {
  id: string;
  filename: string;
  label: string;
  description: string;
  size_mb: number;
  installed: boolean;
  active: boolean;
  path: string | null;
}

export interface SttCapabilities {
  active_engine: string | null;
  word_timestamps: boolean;
  whisper_cli_installed: boolean;
  models_dir: string;
  models: SttModelEntry[];
}

export async function getSttModels(): Promise<SttCapabilities> {
  return httpJson<SttCapabilities>("/api/stt/models");
}

export async function downloadSttModel(
  modelId: string,
): Promise<{ model: SttModelEntry; capabilities: SttCapabilities }> {
  return httpJson("/api/stt/models/download", {
    method: "POST",
    body: JSON.stringify({ model_id: modelId }),
  });
}

export async function transcribeVideoRemote(
  projectId: string,
): Promise<{ captions: CaptionCue[]; revision?: number }> {
  return httpJson(`/api/projects/${encodeURIComponent(projectId)}/transcribe`, {
    method: "POST",
    body: "{}",
  });
}

export interface ExportEvent {
  job?: number;
  active?: boolean;
  project_id?: string | null;
  progress?: ExportProgress | null;
}

export interface MediaPrepProgress {
  project_id: string;
  phase: "poster" | "peaks" | "proxy" | "tracks" | "ready" | "error" | string;
  phase_pct: number;
  overall_pct: number;
  ready_poster: boolean;
  ready_peaks: boolean;
  ready_proxy: boolean;
  done: boolean;
  error?: string;
}

export interface MediaPrepSnapshot {
  seq: number;
  jobs: Record<string, MediaPrepProgress>;
}

export async function fetchMediaPrepSnapshot(): Promise<MediaPrepSnapshot> {
  try {
    return await httpJson<MediaPrepSnapshot>("/api/prep");
  } catch {
    return { seq: 0, jobs: {} };
  }
}

export function subscribeMediaPrep(onSnapshot: (snapshot: MediaPrepSnapshot) => void): () => void {
  if (typeof EventSource === "undefined") return () => {};
  const tok = getBridgeToken();
  const q = tok ? `?token=${encodeURIComponent(tok)}` : "";
  const es = new EventSource(`${bridgeBase()}/api/events${q}`, { withCredentials: true });
  const onPrep = (ev: Event) => {
    const msg = ev as MessageEvent<string>;
    let parsed: MediaPrepSnapshot;
    try {
      parsed = JSON.parse(msg.data) as MediaPrepSnapshot;
    } catch {
      return;
    }
    if (parsed && typeof parsed.jobs === "object" && parsed.jobs !== null) {
      onSnapshot(parsed);
    }
  };
  es.addEventListener("media_prep", onPrep);
  return () => {
    es.removeEventListener("media_prep", onPrep);
    es.close();
  };
}

export function subscribeExportProgress(
  projectId: string,
  onProgress: (progress: ExportProgress) => void,
): () => void {
  if (typeof EventSource === "undefined") return () => {};
  const tok = getBridgeToken();
  const q = tok ? `?token=${encodeURIComponent(tok)}` : "";
  const es = new EventSource(`${bridgeBase()}/api/events${q}`, { withCredentials: true });
  const onExport = (ev: Event) => {
    const msg = ev as MessageEvent<string>;
    let parsed: ExportEvent;
    try {
      parsed = JSON.parse(msg.data) as ExportEvent;
    } catch {
      // ignore malformed SSE payloads
      return;
    }
    if (parsed.active && parsed.project_id === projectId && parsed.progress) {
      onProgress(parsed.progress);
    }
  };
  es.addEventListener("export", onExport);
  return () => {
    es.removeEventListener("export", onExport);
    es.close();
  };
}
