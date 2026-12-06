export type ThemeMode = "dark" | "light";
/** What the person chose: Auto follows the desktop, Dark and Light pin the theme. */
export type ThemePref = "auto" | ThemeMode;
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
  canvas_height?: number;
  video_bitrate?: number;
  watermark?: boolean;
}
/** An effect the CPU fallback exporter can't draw. */
export interface FallbackGap {
  id: string;
  label: string;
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
export type WebcamPlacement = "bubble" | "stack";
export type Reframe = "fit" | "follow";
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

/** A take's filmstrip sprite: tile k shows the frame at k × interval_ms, at column k % cols. */
export interface FilmstripGrid {
  cols: number;
  rows: number;
  count: number;
  tile_w: number;
  tile_h: number;
  interval_ms: number;
  path: string;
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

export interface FrameStyle {
  padding: number;
  radius: number;
  shadow: number;
  inset: number;
  aspect: FrameAspect;
  browser_bar: boolean;
  tilt?: number;
  pitch?: number;
  yaw?: number;
  roll?: number;
  dof?: number;
  grain?: number;
  vignette?: number;
  reframe?: Reframe;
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
  bg_mode?: "none" | "blur" | "cutout" | "backdrop";
  keyframes?: WebcamKeyframe[];
  layout?: WebcamPlacement;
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
  /** Text face; absent is "sans". */
  font?: TextFace;
  /** Text on a filled pill (absent or true) or outlined ink on the picture (false). */
  pill?: boolean;
}

export type TextFace = "sans" | "display" | "mono";

/**
 * A mark on a take (docs/ANNOTATIONS.md), mirrored from Rust's `VideoAnnotation`: the
 * screenshot mark, shown from `start_ms` to `end_ms` on the source clock. Only redactions
 * (`kind: "blur"`) are drawn so far.
 */
export interface VideoAnnotation extends AnnotationItem {
  start_ms: number;
  end_ms: number;
  anchor: "screen" | "frame";
  monitor?: string;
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
  lost_at_ms?: number | null;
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
  /** Cut straight to the zoom and back, with no ramp. */
  instant?: boolean;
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
  /** Redactions burned into `image_path` (Quick Annotate); they are pixels, not marks. */
  baked_redactions?: boolean;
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
  voiceovers?: VoiceOverClip[];
  voiceover_mute?: boolean;
  voiceover_solo?: boolean;
  /** How far auto-duck lowers the music while someone talks, in dB. */
  duck_depth_db?: number;
  /** How long the music takes to dip once speech starts, in ms. */
  duck_attack_ms?: number;
  /** How long the music takes to come back after speech stops, in ms. */
  duck_release_ms?: number;
}

/** The camera's look in a style preset: no keyframes, crop, or whether the take has one. */
export type WebcamLook = Pick<
  WebcamConfig,
  | "shape"
  | "x"
  | "y"
  | "size"
  | "mirror"
  | "auto_shrink_on_zoom"
  | "border"
  | "bg_blur"
  | "bg_mode"
  | "layout"
>;

/** How the mix is processed in a style preset: no narration, no music file. */
export type MixLook = Pick<
  AudioMixConfig,
  | "denoise_mic"
  | "highpass_mic"
  | "normalize_lufs"
  | "target_lufs"
  | "mic_gain"
  | "system_gain"
  | "music_gain"
  | "auto_duck_music"
  | "duck_depth_db"
  | "duck_attack_ms"
  | "duck_release_ms"
>;

/** What a style preset carries from one take to another. */
export interface StudioLook {
  backdrop: BackdropConfig;
  frame: FrameStyle;
  format: string | null;
  transition: TransitionStyle;
  smooth_cursor: boolean;
  click_ripples: boolean;
  show_keystrokes: boolean;
  cursor_scale: number;
  cursor_style: CursorStyle;
  caption_style: CaptionStyle;
  webcam: WebcamLook;
  audio: MixLook;
}

export interface StudioPreset {
  id: string;
  name: string;
  created_at: string;
  look: StudioLook;
}

/** What a rendered mix measured: EBU R128 integrated loudness and true peak. */
export interface MixLoudness {
  integrated_lufs: number;
  true_peak_dbtp: number | null;
}

/**
 * A narration take. `start_ms` is a source time (so the take moves with edits before it);
 * from the output time it maps to, the take plays at 1x for `duration_ms` of real time,
 * trimmed to `in_ms`..`out_ms` of the file. Takes without `anchor` are legacy: their
 * `duration_ms` was wall time multiplied by the project speed.
 */
export interface VoiceOverClip {
  id: string;
  path: string;
  start_ms: number;
  duration_ms: number;
  gain: number;
  anchor?: "output";
  in_ms?: number;
  out_ms?: number;
  group?: string;
  take?: number;
  active?: boolean;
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
};

export interface CameraSegment {
  screen_ms: number;
  camera_ms: number;
  duration_ms: number;
}

export interface CameraSync {
  version: number;
  segments: CameraSegment[];
  pauses?: { screen_ms: number; paused_ms: number }[];
}

/** The studio's playback file: the screen with the camera packed beside it on one clock. */
export interface PreviewVideo {
  path: string;
  width: number;
  height: number;
  /** x, y, width, height of each region in the packed frame. */
  screen: [number, number, number, number];
  camera: [number, number, number, number];
}

export interface VideoProject {
  kind: "video";
  id: string;
  revision?: number;
  /** Marks on the take; redactions replace the recording's pixels in every renderer. */
  annotations?: VideoAnnotation[];
  title: string;
  created_at: string;
  video_path: string;
  proxy_path?: string | null;
  peaks_path?: string | null;
  poster_path?: string | null;
  webcam_path?: string | null;
  camera_sync?: CameraSync | null;
  preview_video?: PreviewVideo | null;
  camera_parts?: string[];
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
  format?: string | null;
  watermark?: boolean;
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
