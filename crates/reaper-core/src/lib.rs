pub mod ai_cut;
pub mod bundle;
mod camera_rec;
pub mod cameras;
pub mod capture;
pub mod cursor_paint;
pub mod export;
pub mod filmstrip;
pub mod format;
pub mod hypr;
pub mod keystroke_privacy;
pub mod notes;
pub mod ocr;
pub mod presets;
pub mod preview;
pub mod probe_cache;
pub mod project;
pub mod redact;
pub mod render_plan;
pub mod scroll;
pub mod telemetry;
pub mod user_file;
pub mod voxtype;

pub use ai_cut::{
    analyze_video_project, apply_agent_patch, transcribe_video_project, AgentVideoPatch,
    AnalysisReport, AnalyzeOptions, CutSuggestion, TranscriptWord,
};
pub use cameras::{list_cameras, CameraDevice, CameraInventory};
pub use capture::{
    background_jobs_running, CaptureCapabilities, CaptureMode, CaptureSource, RecordStartOptions,
    RecorderController, RecordingStatus, ReplayOptions, ScreenshotOptions,
};
pub use export::{
    build_nvenc_export_args, export_video, export_video_checked, export_video_with_progress,
    ExportFailure, ExportOptions, ExportPreset, ExportProgress, ExportResult, EXPORT_CANCELLED,
};
pub use hypr::{HyprClient, HyprMonitor, Rect};
pub use project::{
    export_captions_srt, export_captions_vtt, owned_media_path, AnnotationItem, BackdropConfig,
    CaptionCue, CaptionStyle, CaptionWord, ChapterMarker, FrameStyle, ProjectKind, ProjectSummary,
    ReaperProject, ScreenshotProject, SpeedRamp, VideoProject, VideoTrimRange, WebcamConfig,
    WebcamKeyframe,
};
pub use scroll::{find_vertical_overlap, stitch_png_files, stitch_vertical_frames, RgbaImage};
pub use telemetry::{
    generate_auto_zooms, smooth_cursor_samples, CursorSample, EasingStyle, KeystrokeEvent,
    TelemetrySidecar, ZoomKeyframe,
};
