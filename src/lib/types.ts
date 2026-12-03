export type ThemeMode = "dark" | "light";
export type CaptureMode = "screenshot" | "video";
export type CaptureSource = "region" | "window" | "screen";
export type EasingStyle = "quick" | "smooth" | "mellow";
export type ExportPreset = "share" | "sharp" | "showcase" | "gif";

export interface ExportOptions {
  preset: ExportPreset;
  fps: number;
  max_height?: number;
  max_size_mb?: number;
  output_name?: string;
}
export type AnnotationTool =
  | "select"
  | "arrow"
  | "rect"
  | "ellipse"
  | "pen"
  | "highlight"
  | "spotlight"
  | "blur"
  | "step"
  | "text";
export type WebcamShape = "circle" | "squircle" | "rounded";
export type WebcamLayoutMode = "bubble" | "fullscreen" | "split" | "hidden";
export type CursorStyle = "default" | "pointer" | "ibeam" | "dot";
export type TransitionStyle = "cut" | "fade" | "dissolve" | "zoom-punch";

export interface SpeedRamp {
  id: string;
  start_ms: number;
  end_ms: number;
  speed: number;
}

export interface WebcamKeyframe {
  id: string;
  start_ms: number;
  end_ms: number;
  mode: WebcamLayoutMode;
}

export interface CaptionWord {
  word: string;
  start_ms: number;
  end_ms: number;
}

export interface CaptionCue {
  id: string;
  start_ms: number;
  end_ms: number;
  text: string;
  words?: CaptionWord[];
}

export type CaptionPosition = "bottom" | "center" | "top";
export type CaptionPreset = "pill" | "karaoke" | "outline" | "minimal" | "bold";

export interface CaptionStyle {
  position: CaptionPosition;
  preset: CaptionPreset;
  font_scale: number;
}

export const DEFAULT_CAPTION_STYLE: CaptionStyle = {
  position: "bottom",
  preset: "pill",
  font_scale: 1,
};

export interface ExportProgress {
  frame: number;
  total_frames: number;
  percent: number;
  elapsed_ms: number;
  eta_ms?: number | null;
  stage: string;
  bytes: number;
}

export interface ChapterMarker {
  t_ms: number;
  title: string;
}

export interface CutSuggestion {
  start_ms: number;
  end_ms: number;
  reason: string;
  label: string;
}

export interface AnalysisReport {
  cuts: CutSuggestion[];
  chapters: ChapterMarker[];
  total_saved_ms: number;
  applied: boolean;
}

export interface CameraDevice {
  device: string;
  name: string;
  is_virtual: boolean;
  is_iphone_candidate: boolean;
}

export interface CameraInventory {
  devices: CameraDevice[];
  has_v4l2loopback: boolean;
  has_usbmuxd: boolean;
  iphone_bridge_hint: string;
}

export interface BackdropConfig {
  kind: "gradient" | "solid" | "mesh" | "transparent" | "image";
  preset_id: string;
  color_a: string;
  color_b: string;
  color_c: string;
  angle: number;
  noise?: number;
  halftone?: boolean;
  image_path?: string | null;
  image_blur?: number;
}

export interface CropFrame {
  zoom: number;
  x: number;
  y: number;
}

export type FrameFit = "fit" | "fill";

export interface FrameStyle {
  padding: number;
  radius: number;
  shadow: number;
  inset: number;
  aspect: FrameAspect;
  fit?: FrameFit;
  browser_bar: boolean;
  tilt?: number;
}

export type FrameAspect = "auto" | "16:9" | "21:9" | "4:3" | "1:1" | "4:5" | "9:16";

export interface WebcamConfig {
  enabled: boolean;
  shape: WebcamShape;
  x: number;
  y: number;
  size: number;
  mirror: boolean;
  auto_shrink_on_zoom: boolean;
  border: boolean;
  crop_zoom?: number;
  crop_x?: number;
  crop_y?: number;
  bg_blur?: number;
  keyframes?: WebcamKeyframe[];
}

export type RedactStyle = "pixelate" | "blur" | "solid";

export interface AnnotationPoint {
  x: number;
  y: number;
}

export interface AnnotationItem {
  id: string;
  kind: Exclude<AnnotationTool, "select">;
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  color: string;
  stroke_width: number;
  text?: string;
  step_number?: number;
  points?: AnnotationPoint[];
  redact_style?: RedactStyle;
}

export interface CursorSample {
  t_ms: number;
  x: number;
  y: number;
  clicked: boolean;
  button?: string | null;
  monitor?: string | null;
  shape?: string | null;
}

export interface MonitorTrack {
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  logical_width?: number;
  logical_height?: number;
  video_path: string;
  proxy_path?: string | null;
  first_frame_offset_ms?: number | null;
}

export interface MonitorSwitch {
  t_ms: number;
  from_monitor: string;
  to_monitor: string;
}

export interface KeystrokeEvent {
  t_ms: number;
  label: string;
}

export interface ZoomKeyframe {
  id: string;
  start_ms: number;
  end_ms: number;
  target_x: number;
  target_y: number;
  scale: number;
  easing: EasingStyle;
  auto?: boolean;
  follow_cursor?: boolean;
  instant?: boolean;
}

export type VideoMaskKind = "mask" | "highlight";
export type VideoMaskStyle = "blur" | "pixelate" | "solid";

export interface VideoMask {
  id: string;
  start_ms: number;
  end_ms: number;
  x: number;
  y: number;
  w: number;
  h: number;
  kind: VideoMaskKind;
  style: VideoMaskStyle;
  opacity?: number;
}

export interface AudioLoudnessMetrics {
  integrated_lufs: number;
  true_peak_dbtp: number;
}

export interface StudioPreset {
  id: string;
  name: string;
  backdrop: BackdropConfig;
  frame: FrameStyle;
  smooth_cursor: boolean;
  click_ripples: boolean;
  show_keystrokes: boolean;
  cursor_scale: number;
  cursor_style?: CursorStyle;
  caption_style?: CaptionStyle;
  webcam?: WebcamConfig;
  audio_mix?: AudioMixConfig;
}

export interface TelemetrySidecar {
  version: number;
  width: number;
  height: number;
  fps: number;
  duration_ms: number;
  samples: CursorSample[];
  keystrokes: KeystrokeEvent[];
}

export interface ScreenshotProject {
  kind: "screenshot";
  id: string;
  revision?: number;
  title: string;
  created_at: string;
  image_path: string;
  width: number;
  height: number;
  backdrop: BackdropConfig;
  frame: FrameStyle;
  annotations: AnnotationItem[];
  crop?: CropFrame | null;
  demo_seed?: "dashboard" | "code";
  picture_path?: string | null;
  ocr_text?: string | null;
}

export interface VideoTrimRange {
  start_ms: number;
  end_ms: number;
  cuts: [number, number][];
  speed: number;
  speed_ramps?: SpeedRamp[];
}

export interface AudioMixConfig {
  denoise_mic: boolean;
  highpass_mic: boolean;
  normalize_lufs: boolean;
  target_lufs: number;
  mic_gain: number;
  system_gain: number;
  music_path?: string | null;
  music_gain: number;
  auto_duck_music: boolean;
  auto_duck_system?: boolean;
  duck_depth_db?: number;
  duck_attack_ms?: number;
  duck_release_ms?: number;
}

export const DEFAULT_AUDIO_MIX: AudioMixConfig = {
  denoise_mic: true,
  highpass_mic: true,
  normalize_lufs: true,
  target_lufs: -16,
  mic_gain: 1,
  system_gain: 1,
  music_path: null,
  music_gain: 0.25,
  auto_duck_music: true,
  auto_duck_system: true,
  duck_depth_db: -10,
  duck_attack_ms: 45,
  duck_release_ms: 380,
};

export interface VideoProject {
  kind: "video";
  id: string;
  revision?: number;
  title: string;
  created_at: string;
  video_path: string;
  proxy_path?: string | null;
  peaks_path?: string | null;
  poster_path?: string | null;
  webcam_path?: string | null;
  webcam_offset_ms?: number | null;
  telemetry_path?: string | null;
  cursor_baked_in?: boolean;
  audio_tracks?: string[];
  first_frame_mono_us?: number | null;
  width: number;
  height: number;
  fps: number;
  duration_ms: number;
  backdrop: BackdropConfig;
  frame: FrameStyle;
  trim: VideoTrimRange;
  zooms: ZoomKeyframe[];
  masks?: VideoMask[];
  chapters?: ChapterMarker[];
  transition?: TransitionStyle;
  smooth_cursor: boolean;
  click_ripples: boolean;
  show_keystrokes: boolean;
  cursor_scale: number;
  cursor_style?: CursorStyle;
  captions?: CaptionCue[];
  show_captions?: boolean;
  caption_style?: CaptionStyle;
  webcam?: WebcamConfig;
  audio_mix?: AudioMixConfig;
  preview_audio_path?: string | null;
  telemetry?: TelemetrySidecar | null;
  demo_mode?: boolean;
  monitor_tracks?: MonitorTrack[];
  monitor_switches?: MonitorSwitch[];
  monitor_transition_ms?: number;
}

export type ReaperProject = ScreenshotProject | VideoProject;

export interface HyprWindow {
  address: string;
  class: string;
  title: string;
  at: [number, number];
  size: [number, number];
  mapped?: boolean;
  hidden?: boolean;
  floating?: boolean;
}

export interface CaptureCapabilities {
  has_grim: boolean;
  has_slurp: boolean;
  has_gsr: boolean;
  has_ffmpeg: boolean;
  has_wl_copy: boolean;
  has_nvenc: boolean;
  has_av1: boolean;
  monitors: string[];
  bridge_connected: boolean;
}

export interface RecordingStatus {
  recording: boolean;
  paused: boolean;
  replay_active: boolean;
  elapsed_ms: number;
  active_project_id?: string | null;
  source?: CaptureSource | null;
  fps: number;
  preset: string;
}

export const DEFAULT_WEBCAM: WebcamConfig = {
  enabled: false,
  shape: "circle",
  x: 0.86,
  y: 0.79,
  size: 0.21,
  mirror: true,
  auto_shrink_on_zoom: true,
  border: true,
  crop_zoom: 1,
  crop_x: 0,
  crop_y: 0,
};
