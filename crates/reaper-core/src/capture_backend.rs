use crate::capture::{CaptureSource, RecordStartOptions};
use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBackendId {
    Gsr,
    NativeWayland,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureBackendCapabilities {
    /// Whether window/output capture honors compositor `no_screen_share` privacy rules.
    pub respects_compositor_privacy: bool,
    /// Whether multi-monitor capture can switch displays on a single hardware encoder with IDR sync.
    pub single_encoder_multimon: bool,
    /// Whether frames carry native compositor monotonic presentation timestamps.
    pub frame_pts_native: bool,
    /// Whether broad NVENC/VA-API/AMF/QSV codec presets are ready out of the box.
    pub full_hw_codec_matrix: bool,
}

/// Clean-room MIT backend trait placed in `reaper-core` (avoiding cyclic dependencies with
/// `reaper-capture`). Alpha v1 uses `GsrCaptureBackend` by default while `NativeWaylandBackend`
/// progressively takes over window capture (M1), dynamic single-encoder multi-monitor (M2),
/// and in-process PipeWire + frame-PTS capture (M3).
pub trait CaptureBackend: Send + Sync {
    fn id(&self) -> CaptureBackendId;
    fn name(&self) -> &'static str;
    fn is_available(&self) -> bool;
    fn capabilities(&self) -> CaptureBackendCapabilities;
    fn validate_options(&self, opts: &RecordStartOptions) -> Result<(), String>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct GsrCaptureBackend;

impl GsrCaptureBackend {
    pub fn probe_version() -> Option<String> {
        let out = Command::new("gpu-screen-recorder")
            .arg("--version")
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            (!err.is_empty()).then_some(err)
        } else {
            Some(text)
        }
    }
}

impl CaptureBackend for GsrCaptureBackend {
    fn id(&self) -> CaptureBackendId {
        CaptureBackendId::Gsr
    }

    fn name(&self) -> &'static str {
        "gpu-screen-recorder"
    }

    fn is_available(&self) -> bool {
        Self::probe_version().is_some()
    }

    fn capabilities(&self) -> CaptureBackendCapabilities {
        CaptureBackendCapabilities {
            respects_compositor_privacy: false,
            single_encoder_multimon: false,
            frame_pts_native: false,
            full_hw_codec_matrix: true,
        }
    }

    fn validate_options(&self, opts: &RecordStartOptions) -> Result<(), String> {
        if opts.fps == 0 || opts.fps > 240 {
            return Err("capture fps must be between 1 and 240".into());
        }
        if opts.source == CaptureSource::Region
            && opts.region.is_some_and(|r| r.width < 2 || r.height < 2)
        {
            return Err("capture region must be at least 2x2 pixels".into());
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NativeWaylandBackend;

impl CaptureBackend for NativeWaylandBackend {
    fn id(&self) -> CaptureBackendId {
        CaptureBackendId::NativeWayland
    }

    fn name(&self) -> &'static str {
        "reaper-native-wayland"
    }

    fn is_available(&self) -> bool {
        std::env::var_os("WAYLAND_DISPLAY").is_some()
    }

    fn capabilities(&self) -> CaptureBackendCapabilities {
        CaptureBackendCapabilities {
            respects_compositor_privacy: true,
            single_encoder_multimon: true,
            frame_pts_native: true,
            full_hw_codec_matrix: false,
        }
    }

    fn validate_options(&self, opts: &RecordStartOptions) -> Result<(), String> {
        if opts.fps == 0 || opts.fps > 240 {
            return Err("capture fps must be between 1 and 240".into());
        }
        Ok(())
    }
}

/// Selects the active capture backend. Defaults to `GsrCaptureBackend` for Alpha v1 unless
/// `prefer_native` is true or `REAPER_CAPTURE_BACKEND=native` is explicitly requested.
pub fn select_capture_backend(prefer_native: bool) -> Box<dyn CaptureBackend> {
    let env_choice = std::env::var("REAPER_CAPTURE_BACKEND")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if prefer_native || env_choice == "native" || env_choice == "wayland" {
        Box::new(NativeWaylandBackend)
    } else {
        Box::new(GsrCaptureBackend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_opts() -> RecordStartOptions {
        RecordStartOptions {
            source: CaptureSource::Screen,
            fps: 60,
            audio: "system".into(),
            preset: "sharp".into(),
            display: None,
            window_address: None,
            region: None,
            track_cursor: true,
            auto_zoom: true,
            webcam_enabled: false,
            system_audio_device: None,
            mic_audio_device: None,
            app_audio: None,
            camera_device: None,
            follow_monitor: false,
            use_portal: false,
            overlay_managed: false,
        }
    }

    #[test]
    fn backend_capabilities_reflect_alpha_gsr_vs_native_tradeoffs() {
        let gsr = GsrCaptureBackend;
        let native = NativeWaylandBackend;
        assert_eq!(gsr.id(), CaptureBackendId::Gsr);
        assert!(gsr.capabilities().full_hw_codec_matrix);
        assert!(!gsr.capabilities().respects_compositor_privacy);
        assert_eq!(native.id(), CaptureBackendId::NativeWayland);
        assert!(native.capabilities().respects_compositor_privacy);
        assert!(native.capabilities().single_encoder_multimon);
        assert!(native.capabilities().frame_pts_native);
    }

    #[test]
    fn backend_option_validation_rejects_invalid_fps() {
        let mut opts = sample_opts();
        opts.fps = 0;
        assert!(GsrCaptureBackend.validate_options(&opts).is_err());
        assert!(NativeWaylandBackend.validate_options(&opts).is_err());
        opts.fps = 60;
        assert!(GsrCaptureBackend.validate_options(&opts).is_ok());
        assert!(NativeWaylandBackend.validate_options(&opts).is_ok());
    }

    #[test]
    fn selector_honors_explicit_native_preference() {
        assert_eq!(
            select_capture_backend(true).id(),
            CaptureBackendId::NativeWayland
        );
    }
}
