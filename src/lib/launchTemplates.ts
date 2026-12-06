import { BACKDROP_PRESETS } from "./presets";
import {
  DEFAULT_AUDIO_MIX,
  DEFAULT_CAPTION_STYLE,
  DEFAULT_WEBCAM,
  type FrameAspect,
  type StudioLook,
} from "./types";

export interface LaunchTemplate {
  id: string;
  name: string;
  tagline: string;
  look: StudioLook;
}

const backdropById = (id: string) =>
  BACKDROP_PRESETS.find((b) => b.preset_id === id) ?? BACKDROP_PRESETS[0]!;

const baseAudio = {
  denoise_mic: DEFAULT_AUDIO_MIX.denoise_mic,
  highpass_mic: DEFAULT_AUDIO_MIX.highpass_mic,
  normalize_lufs: DEFAULT_AUDIO_MIX.normalize_lufs,
  target_lufs: DEFAULT_AUDIO_MIX.target_lufs,
  mic_gain: DEFAULT_AUDIO_MIX.mic_gain,
  system_gain: DEFAULT_AUDIO_MIX.system_gain,
  music_gain: DEFAULT_AUDIO_MIX.music_gain,
  auto_duck_music: DEFAULT_AUDIO_MIX.auto_duck_music,
  duck_depth_db: DEFAULT_AUDIO_MIX.duck_depth_db ?? 10,
  duck_attack_ms: DEFAULT_AUDIO_MIX.duck_attack_ms ?? 30,
  duck_release_ms: DEFAULT_AUDIO_MIX.duck_release_ms ?? 260,
};

const baseWebcam = {
  shape: DEFAULT_WEBCAM.shape,
  x: DEFAULT_WEBCAM.x,
  y: DEFAULT_WEBCAM.y,
  size: DEFAULT_WEBCAM.size,
  mirror: DEFAULT_WEBCAM.mirror,
  auto_shrink_on_zoom: DEFAULT_WEBCAM.auto_shrink_on_zoom,
  border: DEFAULT_WEBCAM.border,
  bg_blur: DEFAULT_WEBCAM.bg_blur ?? 0,
  layout: DEFAULT_WEBCAM.layout,
};

export const LAUNCH_TEMPLATES: LaunchTemplate[] = [
  {
    id: "almonk-3d-hero",
    name: "Almonk 3D Hero",
    tagline: "Dark studio · 3/4 perspective · rim highlight",
    look: {
      backdrop: backdropById("obsidian"),
      frame: {
        padding: 64,
        radius: 20,
        shadow: 0.85,
        inset: 0,
        aspect: "16:9",
        browser_bar: false,
        tilt: 0.45,
        pitch: 12,
        yaw: -14,
        roll: -2,
      },
      format: null,
      transition: "dissolve",
      smooth_cursor: true,
      click_ripples: true,
      show_keystrokes: false,
      cursor_scale: 1.25,
      cursor_style: "default",
      caption_style: DEFAULT_CAPTION_STYLE,
      webcam: baseWebcam,
      audio: baseAudio,
    },
  },
  {
    id: "screen-studio-saas",
    name: "Screen Studio SaaS",
    tagline: "Aurora glow · browser chrome · dynamic zoom tilt",
    look: {
      backdrop: backdropById("aurora"),
      frame: {
        padding: 56,
        radius: 18,
        shadow: 0.7,
        inset: 0,
        aspect: "16:9",
        browser_bar: true,
        tilt: 0.35,
        pitch: 6,
        yaw: -6,
        roll: 0,
      },
      format: null,
      transition: "cut",
      smooth_cursor: true,
      click_ripples: true,
      show_keystrokes: true,
      cursor_scale: 1.2,
      cursor_style: "default",
      caption_style: DEFAULT_CAPTION_STYLE,
      webcam: baseWebcam,
      audio: baseAudio,
    },
  },
  {
    id: "linear-feature-drop",
    name: "Linear Feature Drop",
    tagline: "Graphite studio · crisp angled showcase",
    look: {
      backdrop: backdropById("graphite"),
      frame: {
        padding: 52,
        radius: 16,
        shadow: 0.8,
        inset: 0,
        aspect: "16:9",
        browser_bar: false,
        tilt: 0.5,
        pitch: 10,
        yaw: 12,
        roll: 1,
      },
      format: null,
      transition: "fade",
      smooth_cursor: true,
      click_ripples: true,
      show_keystrokes: false,
      cursor_scale: 1.15,
      cursor_style: "dot",
      caption_style: DEFAULT_CAPTION_STYLE,
      webcam: baseWebcam,
      audio: baseAudio,
    },
  },
  {
    id: "social-9-16-punch",
    name: "9:16 Social Punch",
    tagline: "Vertical reel · auto-follow cursor crop",
    look: {
      backdrop: backdropById("ember"),
      frame: {
        padding: 24,
        radius: 18,
        shadow: 0.72,
        inset: 0,
        aspect: "9:16",
        browser_bar: false,
        tilt: 0.3,
        pitch: 5,
        yaw: 0,
        roll: 0,
        reframe: "follow",
      },
      format: null,
      transition: "cut",
      smooth_cursor: true,
      click_ripples: true,
      show_keystrokes: true,
      cursor_scale: 1.35,
      cursor_style: "default",
      caption_style: DEFAULT_CAPTION_STYLE,
      webcam: baseWebcam,
      audio: baseAudio,
    },
  },
  {
    id: "founder-pip-changelog",
    name: "Founder Changelog",
    tagline: "Ocean studio · soft-edge webcam PiP",
    look: {
      backdrop: backdropById("ocean"),
      frame: {
        padding: 56,
        radius: 18,
        shadow: 0.68,
        inset: 0,
        aspect: "16:9",
        browser_bar: true,
        tilt: 0.25,
        pitch: 6,
        yaw: -8,
        roll: 0,
      },
      format: null,
      transition: "dissolve",
      smooth_cursor: true,
      click_ripples: true,
      show_keystrokes: false,
      cursor_scale: 1.15,
      cursor_style: "default",
      caption_style: DEFAULT_CAPTION_STYLE,
      webcam: { ...baseWebcam, size: 0.22, bg_blur: 0.35, border: true },
      audio: baseAudio,
    },
  },
];

export interface ExportedTemplateFile {
  schema: "reaper-template/v1";
  name: string;
  look: StudioLook;
}

export function exportTemplateJson(name: string, look: StudioLook): string {
  const doc: ExportedTemplateFile = {
    schema: "reaper-template/v1",
    name: name.trim() || "Custom Launch Template",
    look,
  };
  return JSON.stringify(doc, null, 2);
}

function aspectFromDimensions(w: number, h: number): FrameAspect {
  if (!(w > 0 && h > 0)) return "16:9";
  const r = w / h;
  if (r < 0.7) return "9:16";
  if (r < 0.9) return "4:5";
  if (r < 1.15) return "1:1";
  if (r < 1.5) return "4:3";
  if (r > 2.05) return "21:9";
  return "16:9";
}

/**
 * Parses either a native `.reaper-template.json` file or a CapCut `draft_content.json`
 * (extracting its canvas aspect ratio & framing into a ready-to-apply StudioLook).
 */
export function parseImportedTemplate(
  raw: string,
  fallbackLook: StudioLook,
): { name: string; look: StudioLook; source: "reaper" | "capcut" } {
  const parsed = JSON.parse(raw) as Record<string, unknown>;
  if (parsed && parsed.schema === "reaper-template/v1" && parsed.look && typeof parsed.look === "object") {
    const look = parsed.look as StudioLook;
    return {
      name: typeof parsed.name === "string" && parsed.name.trim() ? parsed.name.trim() : "Imported template",
      look: {
        ...fallbackLook,
        ...look,
        backdrop: { ...fallbackLook.backdrop, ...look.backdrop },
        frame: { ...fallbackLook.frame, ...look.frame },
        webcam: { ...fallbackLook.webcam, ...look.webcam },
        audio: { ...fallbackLook.audio, ...look.audio },
      },
      source: "reaper",
    };
  }
  const canvas = parsed?.canvas_config as { width?: number; height?: number; ratio?: string } | undefined;
  if (canvas && (typeof canvas.width === "number" || typeof canvas.ratio === "string")) {
    const aspect =
      canvas.ratio === "9:16" ||
      canvas.ratio === "16:9" ||
      canvas.ratio === "1:1" ||
      canvas.ratio === "4:5" ||
      canvas.ratio === "4:3" ||
      canvas.ratio === "21:9"
        ? canvas.ratio
        : aspectFromDimensions(Number(canvas.width ?? 1920), Number(canvas.height ?? 1080));
    const isVertical = aspect === "9:16" || aspect === "4:5";
    const draftName =
      typeof parsed.name === "string" && parsed.name.trim()
        ? parsed.name.trim()
        : `CapCut ${aspect} Template`;
    return {
      name: draftName,
      source: "capcut",
      look: {
        ...fallbackLook,
        frame: {
          ...fallbackLook.frame,
          aspect,
          padding: isVertical ? 24 : 52,
          radius: 18,
          shadow: 0.72,
          reframe: isVertical ? "follow" : fallbackLook.frame.reframe,
        },
      },
    };
  }
  throw new Error("Unsupported template JSON (expected a Reaper template or CapCut draft_content.json).");
}
