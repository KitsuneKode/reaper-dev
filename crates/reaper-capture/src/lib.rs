pub mod dmabuf_probe;
pub mod multimon_session;
pub mod shm_capture;
pub mod toplevel_capture;
pub mod wayland_probe;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureSessionSpec {
    pub output_name: String,
    pub fps: u32,
    pub include_cursor: bool,
    pub color_range: String,
    pub pixel_format: String,
    pub output_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureMetrics {
    pub backend: String,
    pub frames_captured: u64,
    pub duration_ms: u64,
    pub effective_fps: f64,
    pub first_frame_mono_ns: Option<u64>,
    pub dmabuf_formats: Vec<String>,
    pub shm_formats: Vec<String>,
    pub buffer_width: u32,
    pub buffer_height: u32,
}
