import type {
  ExportOptions,
  ExportPreset,
  FrameAspect,
  FrameFit,
  TransitionStyle,
} from "../../lib/types";

export type InspectorTab = "canvas" | "motion" | "audio" | "camera";

export const HOLD_MS = 220;
export const TAP_SLOP_PX = 4;
export const SKIP_MS = 1000;
export const SHUTTLE_MAX = 4;
export const HOVER_W = 208;
export const FILM_FRAMES = 24;
export const FILM_TRACK_H = 52;
export const WAVE_H = 12;
export const TL_ZOOM_MIN = 1;
export const TL_ZOOM_MAX = 8;
export const SPEEDS = [1, 1.25, 1.5, 2];
export const COMPACT_QUERY = "(max-width: 1023px)";

export const DEFAULT_EXPORT_PRESET: ExportPreset = "share";
export const SHARE_MAX_HEIGHT = 1080;

export const EXPORT_PRESETS: { value: ExportPreset; label: string; hint: string }[] = [
  { value: "share", label: "Share (H.264)", hint: "Share · 1080p H.264, plays everywhere" },
  {
    value: "sharp",
    label: "Master (HEVC)",
    hint: "Master · source size, 10-bit HEVC (8-bit fallback)",
  },
  {
    value: "showcase",
    label: "Showcase (AV1)",
    hint: "Showcase · source size, 10-bit AV1 (8-bit fallback)",
  },
  { value: "gif", label: "GIF", hint: "GIF · silent loop" },
];

export type SocialPresetId = "x" | "linkedin" | "portrait" | "vertical" | "github";

export interface SocialPreset {
  id: SocialPresetId;
  label: string;
  hint: string;
  aspect: FrameAspect;
  preset: ExportPreset;
  maxHeight: number;
  fps?: number;
  maxSizeMb?: number;
  maxBytes?: number;
}

export const GITHUB_MAX_MB = 10;
export const BYTES_PER_MB = 1_000_000;
export const GITHUB_MAX_BYTES = GITHUB_MAX_MB * BYTES_PER_MB;

export const SOCIAL_PRESETS: SocialPreset[] = [
  {
    id: "x",
    label: "X 16:9",
    hint: "X · 16:9 at 1080p, H.264",
    aspect: "16:9",
    preset: "share",
    maxHeight: 1080,
  },
  {
    id: "linkedin",
    label: "LinkedIn 1:1",
    hint: "LinkedIn feed · square 1080, H.264",
    aspect: "1:1",
    preset: "share",
    maxHeight: 1080,
  },
  {
    id: "portrait",
    label: "Portrait 4:5",
    hint: "Instagram and LinkedIn portrait · 1080×1350, H.264",
    aspect: "4:5",
    preset: "share",
    maxHeight: 1350,
  },
  {
    id: "vertical",
    label: "Vertical 9:16",
    hint: "Reels, Shorts and TikTok · 1080×1920, H.264",
    aspect: "9:16",
    preset: "share",
    maxHeight: 1920,
  },
  {
    id: "github",
    label: "GitHub <10 MB",
    hint: "README and PR uploads · 720p at 30 fps, sized for the 10 MB limit",
    aspect: "auto",
    preset: "share",
    maxHeight: 720,
    fps: 30,
    maxSizeMb: GITHUB_MAX_MB,
    maxBytes: GITHUB_MAX_BYTES,
  },
];

export function socialPresetById(id: SocialPresetId | null): SocialPreset | null {
  return SOCIAL_PRESETS.find((s) => s.id === id) ?? null;
}

export function activeSocialPreset(
  id: SocialPresetId | null,
  aspect: FrameAspect,
  preset: ExportPreset,
): SocialPreset | null {
  const social = socialPresetById(id);
  return social && social.aspect === aspect && social.preset === preset ? social : null;
}

export function exportOptionsFor(
  preset: ExportPreset,
  fps: number,
  social?: SocialPreset | null,
): ExportOptions {
  if (social && social.preset === preset)
    return {
      preset,
      fps: Math.min(fps, social.fps ?? fps),
      max_height: social.maxHeight,
      ...(social.maxSizeMb ? { max_size_mb: social.maxSizeMb } : {}),
    };
  return preset === "share" ? { preset, fps, max_height: SHARE_MAX_HEIGHT } : { preset, fps };
}

const SHARE_BITS_PER_PIXEL = 0.06;

export function estimateShareBytes(durationMs: number, height: number, fps: number): number {
  const width = Math.round((height * 16) / 9);
  const bitsPerSecond = width * height * fps * SHARE_BITS_PER_PIXEL;
  return Math.round((bitsPerSecond / 8) * (Math.max(0, durationMs) / 1000));
}

export const FRAME_ASPECTS: { value: FrameAspect; label: string }[] = [
  { value: "auto", label: "Auto" },
  { value: "16:9", label: "16:9" },
  { value: "21:9", label: "21:9" },
  { value: "4:3", label: "4:3" },
  { value: "1:1", label: "1:1" },
  { value: "4:5", label: "4:5" },
  { value: "9:16", label: "9:16" },
];

export const FRAME_FITS: { value: FrameFit; label: string }[] = [
  { value: "fit", label: "Fit" },
  { value: "fill", label: "Fill (follow)" },
];

export const TRANSITION_LABEL: Record<TransitionStyle, string> = {
  cut: "Cut",
  fade: "Fade",
  dissolve: "Dissolve",
  "zoom-punch": "Punch",
};

export const TRANSITIONS: TransitionStyle[] = ["cut", "fade", "dissolve", "zoom-punch"];

export const INSPECTOR_TABS: { value: InspectorTab; label: string }[] = [
  { value: "canvas", label: "Canvas" },
  { value: "motion", label: "Motion" },
  { value: "audio", label: "Audio" },
  { value: "camera", label: "Camera" },
];

export function isInspectorTab(v: unknown): v is InspectorTab {
  return v === "canvas" || v === "motion" || v === "audio" || v === "camera";
}
