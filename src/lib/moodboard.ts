import { BACKDROP_PRESETS } from "./presets";
import { LAUNCH_TEMPLATES, type LaunchTemplate } from "./launchTemplates";
import {
  DEFAULT_AUDIO_MIX,
  DEFAULT_CAPTION_STYLE,
  DEFAULT_WEBCAM,
  type FrameAspect,
} from "./types";

export interface MoodboardSpec {
  id: string;
  name: string;
  tagline?: string;
  backdropId?: string;
  aspect?: FrameAspect;
  browserBar?: boolean;
  pitch?: number;
  yaw?: number;
  roll?: number;
  tilt?: number;
  dof?: number;
  grain?: number;
  vignette?: number;
  padding?: number;
  radius?: number;
  shadow?: number;
  webcamBgMode?: "none" | "blur" | "cutout" | "backdrop";
}

export const REX_FILM_SPEC: MoodboardSpec = {
  id: "rex-film-director",
  name: "Rex Film Director",
  tagline: "29° elevation · -42° azimuth · optical DoF · 24 fps grain",
  backdropId: "obsidian",
  aspect: "16:9",
  browserBar: false,
  pitch: 24,
  yaw: -28,
  roll: -4,
  tilt: 0.35,
  dof: 0.24,
  grain: 0.035,
  vignette: 0.28,
  padding: 44,
  radius: 20,
  shadow: 0.9,
};

function clamp(v: number, lo: number, hi: number): number {
  return Number.isFinite(v) ? Math.max(lo, Math.min(hi, v)) : lo;
}

export function templateFromMoodboard(spec: MoodboardSpec): LaunchTemplate {
  const backdrop =
    BACKDROP_PRESETS.find((b) => b.preset_id === spec.backdropId) ?? BACKDROP_PRESETS[0]!;
  return {
    id: spec.id.trim() || "moodboard-custom",
    name: spec.name.trim() || "Moodboard Look",
    tagline: spec.tagline?.trim() || "Generated from moodboard reference",
    look: {
      backdrop,
      frame: {
        padding: clamp(spec.padding ?? 52, 0, 140),
        radius: clamp(spec.radius ?? 18, 0, 40),
        shadow: clamp(spec.shadow ?? 0.8, 0, 1),
        inset: 0,
        aspect: spec.aspect ?? "16:9",
        browser_bar: Boolean(spec.browserBar),
        tilt: clamp(spec.tilt ?? 0.3, 0, 1),
        pitch: clamp(spec.pitch ?? 0, -35, 35),
        yaw: clamp(spec.yaw ?? 0, -35, 35),
        roll: clamp(spec.roll ?? 0, -20, 20),
        dof: clamp(spec.dof ?? 0, 0, 1),
        grain: clamp(spec.grain ?? 0, 0, 1),
        vignette: clamp(spec.vignette ?? 0, 0, 1),
      },
      format: null,
      transition: "cut",
      smooth_cursor: true,
      click_ripples: true,
      show_keystrokes: false,
      cursor_scale: 1.2,
      cursor_style: "default",
      caption_style: DEFAULT_CAPTION_STYLE,
      webcam: {
        shape: DEFAULT_WEBCAM.shape,
        x: DEFAULT_WEBCAM.x,
        y: DEFAULT_WEBCAM.y,
        size: DEFAULT_WEBCAM.size,
        mirror: DEFAULT_WEBCAM.mirror,
        auto_shrink_on_zoom: DEFAULT_WEBCAM.auto_shrink_on_zoom,
        border: DEFAULT_WEBCAM.border,
        bg_blur: spec.webcamBgMode === "blur" ? 0.65 : (DEFAULT_WEBCAM.bg_blur ?? 0),
        bg_mode: spec.webcamBgMode ?? "none",
        layout: DEFAULT_WEBCAM.layout,
      },
      audio: {
        ...DEFAULT_AUDIO_MIX,
        duck_depth_db: DEFAULT_AUDIO_MIX.duck_depth_db ?? -10,
      },
    },
  };
}

export function moodboardFromPrompt(prompt: string): LaunchTemplate {
  const p = prompt.toLowerCase();
  const isFilmed = /\b(rex|film|cinema|macro|lens|dof|grain|bokeh)\b/.test(p);
  const isVertical = /\b(vertical|reel|short|tiktok|9:16|mobile)\b/.test(p);
  const isSaas = /\b(saas|browser|chrome|aurora|linear|product)\b/.test(p);
  const wantsCutout = /\b(cutout|transparent|remove background|floating speaker)\b/.test(p);
  if (isFilmed) {
    return templateFromMoodboard({
      ...REX_FILM_SPEC,
      aspect: isVertical ? "9:16" : "16:9",
      webcamBgMode: wantsCutout ? "cutout" : "none",
    });
  }
  if (isSaas) {
    const base =
      LAUNCH_TEMPLATES.find((t) => t.id === "screen-studio-saas") ?? LAUNCH_TEMPLATES[0]!;
    return {
      ...base,
      id: "moodboard-saas",
      name: "Moodboard SaaS",
      look: {
        ...base.look,
        frame: { ...base.look.frame, aspect: isVertical ? "9:16" : "16:9" },
        webcam: { ...base.look.webcam, bg_mode: wantsCutout ? "cutout" : "none" },
      },
    };
  }
  return templateFromMoodboard({
    id: "moodboard-studio",
    name: "Moodboard Studio",
    tagline: prompt.trim().slice(0, 64) || "Custom studio look",
    backdropId: isVertical ? "aurora" : "graphite",
    aspect: isVertical ? "9:16" : "16:9",
    browserBar: false,
    pitch: 10,
    yaw: -12,
    roll: -1.5,
    dof: 0.12,
    grain: 0.02,
    vignette: 0.18,
    webcamBgMode: wantsCutout ? "cutout" : "blur",
  });
}
