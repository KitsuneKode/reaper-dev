pub mod ai_cut;
pub mod cameras;
pub mod capture;
pub mod capture_backend;
pub mod export;
pub mod hypr;
pub mod project;
pub mod scroll;
pub mod storage;
pub mod telemetry;
pub mod typegen;

pub use ai_cut::{
    analyze_video_project, apply_agent_patch, transcribe_video_project, AgentVideoPatch,
    AnalysisReport, AnalyzeOptions, CutSuggestion, TranscriptWord,
};
pub use cameras::{list_cameras, CameraDevice, CameraInventory};
pub use capture::{
    CaptureCapabilities, CaptureMode, CaptureSource, RecordStartOptions, RecorderController,
    RecordingStatus, ReplayOptions, ScreenshotOptions,
};
pub use export::{
    build_nvenc_export_args, export_video, export_video_with_progress, ExportOptions, ExportPreset,
    ExportProgress, ExportResult, EXPORT_CANCELLED,
};
pub use hypr::{HyprClient, HyprMonitor, Rect};
pub use project::{
    delete_preset, export_captions_srt, export_captions_vtt, list_presets, presets_dir,
    save_preset, AnnotationItem, BackdropConfig, CaptionCue, CaptionStyle, CaptionWord,
    ChapterMarker, FrameStyle, ProjectKind, ProjectSummary, ReaperProject, ScreenshotProject,
    SpeedRamp, StudioPreset, VideoMask, VideoProject, VideoTrimRange, WebcamConfig, WebcamKeyframe,
};
pub use scroll::{find_vertical_overlap, stitch_png_files, stitch_vertical_frames, RgbaImage};
pub use telemetry::{
    generate_auto_zooms, smooth_cursor_samples, CursorSample, EasingStyle, KeystrokeEvent,
    TelemetrySidecar, ZoomKeyframe,
};
