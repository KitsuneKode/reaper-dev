// Generated from crates/reaper-core via ts-rs (`bun run typegen`). Do not hand-edit.

export type CaptureMode = "screenshot" | "video";

export type CaptureSource = "region" | "window" | "screen";

export type CaptureCapabilities = {
  has_grim: boolean;
  has_slurp: boolean;
  has_gsr: boolean;
  has_ffmpeg: boolean;
  has_wl_copy: boolean;
  has_nvenc: boolean;
  has_av1: boolean;
  monitors: Array<string>;
  bridge_connected: boolean;
};

export type AudioDeviceInfo = { id: string; label: string; kind: string };

export type AudioInventory = {
  outputs: Array<AudioDeviceInfo>;
  inputs: Array<AudioDeviceInfo>;
  apps: Array<string>;
};

export type RecordingStatus = {
  recording: boolean;
  paused: boolean;
  replay_active: boolean;
  phase: string;
  elapsed_ms: number;
  active_project_id: string | null;
  source: CaptureSource | null;
  fps: number;
  preset: string;
};

export type MediaPrepProgress = {
  project_id: string;
  phase: string;
  phase_pct: number;
  overall_pct: number;
  ready_poster: boolean;
  ready_peaks: boolean;
  ready_proxy: boolean;
  done: boolean;
  error: string | null;
};

export type ExportPreset = "share" | "sharp" | "showcase" | "gif";

export type ExportOptions = {
  preset: ExportPreset;
  fps: number;
  max_height: number | null;
  max_size_mb: number | null;
  output_name: string | null;
};

export type ExportProgress = {
  frame: number;
  total_frames: number;
  percent: number;
  elapsed_ms: number;
  eta_ms: number | null;
  stage: string;
  bytes: number;
};

export type ExportResult = { output_path: string; size_bytes: number; preset: ExportPreset };
