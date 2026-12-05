import type {
  AnalysisReport,
  CameraInventory,
  CaptionCue,
  CaptureCapabilities,
  CaptureSource,
  ExportOptions,
  FallbackGap,
  FilmstripGrid,
  HyprWindow,
  ReaperProject,
  RecordingStatus,
  ScreenshotProject,
  TelemetrySidecar,
  ThemeMode,
  VideoProject,
} from "./types";
import type { BridgeExportEvent } from "./exportJobs";
import { createBridgeHealth } from "./bridgeHealth";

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
  /** Effects the CPU fallback would leave out; the export waits for consent. */
  fallbackGaps?: FallbackGap[];

  constructor(
    message: string,
    status: number,
    currentRevision?: number,
    fallbackGaps?: FallbackGap[],
  ) {
    super(message);
    this.name = "BridgeHttpError";
    this.status = status;
    this.currentRevision = currentRevision;
    this.fallbackGaps = fallbackGaps;
  }
}

let reauthInFlight: Promise<boolean> | null = null;

async function tryDesktopReauth(): Promise<boolean> {
  if (typeof window === "undefined") return false;
  const shell = (window as unknown as { reaperShell?: { reauth?: () => Promise<boolean> } })
    .reaperShell;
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

/** A bridge call that got no answer in time. */
export class BridgeTimeoutError extends Error {
  constructor(message = "The engine took too long to answer. Try again.") {
    super(message);
    this.name = "BridgeTimeoutError";
  }
}

/** A bridge call that couldn't reach the engine at all. */
export class BridgeOfflineError extends Error {
  constructor(cause?: unknown) {
    super("Can’t reach the engine. Reaper keeps trying to reconnect.", { cause });
    this.name = "BridgeOfflineError";
  }
}

/** How long a call may take before it gives up, by kind of work. */
export const BRIDGE_TIMEOUT_MS = {
  /** Reads, saves and small commands: the engine answers these in well under a second. */
  control: 15_000,
  /** Work the person waits on: a region pick, a portal dialog, a stop that finalizes files. */
  interactive: 4 * 60_000,
  /** Heavy jobs: silence analysis, the audio mix. */
  heavy: 10 * 60_000,
  /** Speech to text over a long take. */
  transcribe: 20 * 60_000,
  /** File pickers, which wait for the person. */
  picker: 30 * 60_000,
} as const;

export interface CallOptions {
  /** Cancels the call; the promise rejects with an AbortError. */
  signal?: AbortSignal;
  timeoutMs?: number;
}

type HttpInit = RequestInit & { timeoutMs?: number };

export const bridgeHealth = createBridgeHealth({
  probe: () => httpJson<RecordingStatus>("/api/status", { timeoutMs: 4000 }),
});

function isAbort(err: unknown): boolean {
  return err instanceof DOMException && (err.name === "AbortError" || err.name === "TimeoutError");
}

async function httpJson<T>(path: string, init: HttpInit = {}, retried = false): Promise<T> {
  const { timeoutMs = BRIDGE_TIMEOUT_MS.control, signal: callerSignal, ...rest } = init;
  const tok = getBridgeToken();
  const extraHeaders = rest.headers as Record<string, string> | undefined;
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
    ...(tok ? { "X-Reaper-Token": tok } : undefined),
    ...extraHeaders,
  };
  const timer = AbortSignal.timeout(timeoutMs);
  const signal = callerSignal ? AbortSignal.any([callerSignal, timer]) : timer;
  const cheap = timeoutMs <= BRIDGE_TIMEOUT_MS.control;
  let res: Response;
  try {
    res = await fetch(`${bridgeBase()}${path}`, {
      credentials: "include",
      ...rest,
      headers,
      signal,
    });
  } catch (err) {
    if (callerSignal?.aborted) throw err;
    if (timer.aborted || isAbort(err)) {
      if (cheap) bridgeHealth.report("down");
      throw new BridgeTimeoutError();
    }
    bridgeHealth.report("down");
    throw new BridgeOfflineError(err);
  }
  if (res.headers.get("content-type")?.includes("json")) bridgeHealth.report("up");
  if (res.status === 401 && !retried && (await tryDesktopReauth())) {
    return httpJson<T>(path, init, true);
  }
  try {
    if (!res.ok) {
      const err = (await res.json().catch((e: unknown) => {
        if (isAbort(e)) throw e;
        return {};
      })) as {
        error?: string;
        current_revision?: number;
        fallback_gaps?: FallbackGap[];
      };
      throw new BridgeHttpError(
        err.error ?? "",
        res.status,
        err.current_revision,
        err.fallback_gaps,
      );
    }
    return (await res.json()) as T;
  } catch (err) {
    if (callerSignal?.aborted || !isAbort(err)) throw err;
    throw new BridgeTimeoutError();
  }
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

const FILMSTRIP_BUSY_RETRIES = 40;

/** Waits `ms`, or less if `signal` aborts first; resolves to whether the wait ran out. */
export function waitUnlessAborted(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  return new Promise((resolve) => {
    const done = (ran: boolean) => {
      window.clearTimeout(id);
      signal.removeEventListener("abort", onAbort);
      resolve(ran);
    };
    const onAbort = () => done(false);
    const id = window.setTimeout(() => done(true), ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}
const FILMSTRIP_BUSY_WAIT_MS = 1500;

/** The take's filmstrip grid; the bridge makes it on first ask, answering 503 while it works. */
export async function fetchProjectFilmstrip(
  projectId: string,
  signal: AbortSignal,
  retries = FILMSTRIP_BUSY_RETRIES,
): Promise<FilmstripGrid | null> {
  try {
    return await httpJson<FilmstripGrid | null>(
      `/api/projects/${encodeURIComponent(projectId)}/filmstrip`,
      { signal, timeoutMs: 30_000 },
    );
  } catch (err) {
    if (signal.aborted || retries <= 0) return null;
    if (!(err instanceof BridgeHttpError) || err.status !== 503) return null;
    if (!(await waitUnlessAborted(FILMSTRIP_BUSY_WAIT_MS, signal))) return null;
    return fetchProjectFilmstrip(projectId, signal, retries - 1);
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
  opts: CallOptions = {},
): Promise<{
  preview_audio_path: string | null;
  lufs: number | null;
  loudness?: import("./types").MixLoudness | null;
  revision?: number;
}> {
  return httpJson(`/api/projects/${encodeURIComponent(projectId)}/audio-mix`, {
    method: "POST",
    body: JSON.stringify(config),
    timeoutMs: BRIDGE_TIMEOUT_MS.heavy,
    ...opts,
  });
}

/** Saved style presets, by name. */
export async function listStudioPresets(): Promise<import("./types").StudioPreset[]> {
  return httpJson("/api/presets");
}

/** Saves a look under `name`; the bridge gives it its id. */
export async function saveStudioPreset(
  name: string,
  look: import("./types").StudioLook,
): Promise<import("./types").StudioPreset> {
  return httpJson("/api/presets", { method: "POST", body: JSON.stringify({ name, look }) });
}

export async function deleteStudioPreset(id: string): Promise<{ deleted: boolean }> {
  return httpJson(`/api/presets/${encodeURIComponent(id)}`, { method: "DELETE" });
}

/** Asks the bridge to build the packed camera preview of an older take. */
export async function requestPreviewVideo(projectId: string): Promise<{ started: boolean }> {
  return httpJson(`/api/projects/${encodeURIComponent(projectId)}/preview`, { method: "POST" });
}

export async function analyzeVideoRemote(
  projectId: string,
  apply = true,
  opts: CallOptions = {},
): Promise<AnalysisReport> {
  return httpJson<AnalysisReport>(`/api/projects/${encodeURIComponent(projectId)}/analyze`, {
    method: "POST",
    body: JSON.stringify({ apply }),
    timeoutMs: BRIDGE_TIMEOUT_MS.heavy,
    ...opts,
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

/** The desktop's light or dark mode, or null when it doesn't say or the bridge is away. */
export async function fetchAppearance(): Promise<ThemeMode | null> {
  try {
    const { mode } = await httpJson<{ mode: ThemeMode | null }>("/api/appearance");
    return mode === "dark" || mode === "light" ? mode : null;
  } catch {
    return null;
  }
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
    timeoutMs: BRIDGE_TIMEOUT_MS.interactive,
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
    timeoutMs: BRIDGE_TIMEOUT_MS.interactive,
  });
}

export async function stopRecording(): Promise<VideoProject> {
  return httpJson<VideoProject>("/api/record/stop", {
    method: "POST",
    body: "{}",
    timeoutMs: BRIDGE_TIMEOUT_MS.interactive,
  });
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
    timeoutMs: BRIDGE_TIMEOUT_MS.interactive,
  });
}

export async function saveReplayBuffer(): Promise<{ ok: boolean; dir: string }> {
  return httpJson<{ ok: boolean; dir: string }>("/api/replay/save", {
    method: "POST",
    body: "{}",
    timeoutMs: BRIDGE_TIMEOUT_MS.interactive,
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
    timeoutMs: 30_000,
  });
}

export async function ocrImageRemote(
  imagePath: string,
  copy = true,
  dataUrl?: string,
  opts: CallOptions = {},
): Promise<{ text: string; copied: boolean }> {
  return httpJson("/api/ocr", {
    method: "POST",
    body: JSON.stringify(dataUrl ? { data_url: dataUrl, copy } : { image_path: imagePath, copy }),
    timeoutMs: 2 * 60_000,
    ...opts,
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
      timeoutMs: 60_000,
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

/** Saves (and optionally copies) a PNG sent as raw bytes: no base64 on either side. */
export async function exportPngBlob(
  png: Blob,
  filename: string,
  copy: boolean,
): Promise<{ path?: string; copied: boolean }> {
  const q = new URLSearchParams({ filename, copy: copy ? "1" : "0" });
  try {
    return await httpJson(`/api/export/png?${q.toString()}`, {
      method: "POST",
      body: png,
      headers: { "Content-Type": "image/png" },
      timeoutMs: 60_000,
    });
  } catch (err) {
    if (copy && navigator.clipboard && "ClipboardItem" in window) {
      await navigator.clipboard.write([new ClipboardItem({ "image/png": png })]);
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
      timeoutMs: BRIDGE_TIMEOUT_MS.picker,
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

export async function startVideoExport(
  projectId: string,
  options: ExportOptions,
  expectedRevision: number | undefined,
  acceptFallbackGaps: boolean,
): Promise<{ job: number }> {
  return httpJson("/api/export/video/start", {
    timeoutMs: 60_000,
    method: "POST",
    body: JSON.stringify({
      project_id: projectId,
      options,
      ...(typeof expectedRevision === "number" ? { expected_revision: expectedRevision } : {}),
      ...(acceptFallbackGaps ? { accept_fallback_gaps: true } : {}),
    }),
  });
}

export async function cancelVideoExport(job: number): Promise<{ cancelled: boolean }> {
  return httpJson("/api/export/cancel", { method: "POST", body: JSON.stringify({ job }) });
}

export async function fetchExportStatus(): Promise<BridgeExportEvent> {
  return httpJson("/api/export/status");
}

export async function copyExportedFile(path: string): Promise<void> {
  await httpJson<{ ok: boolean }>("/api/clipboard/copy-file", {
    method: "POST",
    body: JSON.stringify({ path }),
  });
}

export async function fetchCurrentWallpaper(): Promise<{ path: string; source?: string }> {
  return httpJson("/api/wallpaper");
}

export async function pickImageFile(): Promise<PickedFile> {
  const res = await httpJson<Partial<PickedFile>>("/api/dialog/pick-image", {
    method: "POST",
    body: "{}",
    timeoutMs: BRIDGE_TIMEOUT_MS.picker,
  });
  return {
    supported: res.supported !== false,
    path: typeof res.path === "string" && res.path ? res.path : null,
    ...(typeof res.error === "string" && res.error ? { error: res.error } : {}),
  };
}

/** With `draft`, the bridge returns the captions without saving them over the current ones. */
export async function transcribeVideoRemote(
  projectId: string,
  opts: { draft?: boolean } & CallOptions = {},
): Promise<{ captions: CaptionCue[]; revision?: number; draft?: boolean }> {
  const { draft, ...call } = opts;
  return httpJson(`/api/projects/${encodeURIComponent(projectId)}/transcribe`, {
    method: "POST",
    body: JSON.stringify({ draft: Boolean(draft) }),
    timeoutMs: BRIDGE_TIMEOUT_MS.transcribe,
    ...call,
  });
}

export function subscribeExportEvents(
  onEvent: (ev: BridgeExportEvent) => void,
  onOpen: () => void,
): () => void {
  if (typeof EventSource === "undefined") return () => {};
  const tok = getBridgeToken();
  const q = tok ? `?token=${encodeURIComponent(tok)}` : "";
  const es = new EventSource(`${bridgeBase()}/api/events${q}`, { withCredentials: true });
  const onExport = (ev: Event) => {
    try {
      onEvent(JSON.parse((ev as MessageEvent<string>).data) as BridgeExportEvent);
    } catch {
      // ignore malformed SSE payloads
    }
  };
  es.addEventListener("export", onExport);
  es.addEventListener("open", onOpen);
  return () => {
    es.removeEventListener("export", onExport);
    es.removeEventListener("open", onOpen);
    es.close();
  };
}

export const VOICEOVER_UPLOAD_TIMEOUT_MS = 90_000;

/** Removes an uploaded take that never made it into the project. */
export async function deleteVoiceOver(projectId: string, path: string): Promise<void> {
  const file = path.split("/").pop() ?? "";
  await httpJson(
    `/api/media/voiceover?project=${encodeURIComponent(projectId)}&file=${encodeURIComponent(file)}`,
    { method: "DELETE" },
  );
}

/** Sends a take's bytes; the bridge keeps it in the media folder and answers with its path. */
export async function uploadVoiceOver(projectId: string, take: Blob): Promise<string> {
  const type = take.type.toLowerCase().startsWith("audio/ogg") ? "audio/ogg" : "audio/webm";
  const res = await httpJson<{ path: string }>(
    `/api/media/voiceover?project=${encodeURIComponent(projectId)}`,
    {
      method: "POST",
      headers: { "Content-Type": type },
      body: take,
      timeoutMs: VOICEOVER_UPLOAD_TIMEOUT_MS,
    },
  );
  return res.path;
}
