use serde::{Deserialize, Serialize};
use std::process::Command;

/// Readiness report for Reaper's zero-copy DMA-BUF + hardware-encode pipeline across NVIDIA, AMD, and Intel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeDmaBufReadiness {
    pub has_ext_image_copy_capture: bool,
    pub has_linux_dmabuf: bool,
    pub has_drm_render_node: bool,
    pub nvenc_encoders: Vec<String>,
    pub hw_encoders: Vec<String>,
    pub ready_for_zero_copy: bool,
}

/// Evaluates zero-copy DMA-BUF readiness purely from discovered Wayland globals,
/// DRM render-node availability, and FFmpeg hardware encoder names (NVENC, VA-API, QSV, AMF).
pub fn evaluate_dmabuf_readiness(
    globals: &[String],
    has_drm_render_node: bool,
    hw_encoders: Vec<String>,
) -> NativeDmaBufReadiness {
    let has_ext_image_copy_capture = globals
        .iter()
        .any(|g| g == "ext_image_copy_capture_manager_v1");
    let has_linux_dmabuf = globals.iter().any(|g| g == "zwp_linux_dmabuf_v1");
    let nvenc_encoders: Vec<String> = hw_encoders
        .iter()
        .filter(|e| e.ends_with("_nvenc"))
        .cloned()
        .collect();
    let ready_for_zero_copy = has_ext_image_copy_capture
        && has_linux_dmabuf
        && has_drm_render_node
        && !hw_encoders.is_empty();
    NativeDmaBufReadiness {
        has_ext_image_copy_capture,
        has_linux_dmabuf,
        has_drm_render_node,
        nvenc_encoders,
        hw_encoders,
        ready_for_zero_copy,
    }
}

/// Detects available hardware video encoders (NVENC, VA-API, QSV, AMF) reported by `ffmpeg -encoders`.
pub fn detect_hw_encoders() -> Vec<String> {
    let Ok(out) = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut found = Vec::new();
    for want in [
        "h264_nvenc",
        "hevc_nvenc",
        "av1_nvenc",
        "h264_vaapi",
        "hevc_vaapi",
        "av1_vaapi",
        "h264_qsv",
        "hevc_qsv",
        "h264_amf",
        "hevc_amf",
    ] {
        let present = text.lines().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with('V') && trimmed.split_whitespace().nth(1) == Some(want)
        });
        if present {
            found.push(want.to_string());
        }
    }
    found
}

/// Detects available hardware NVENC video encoders reported by `ffmpeg -encoders`.
pub fn detect_nvenc_encoders() -> Vec<String> {
    detect_hw_encoders()
        .into_iter()
        .filter(|e| e.ends_with("_nvenc"))
        .collect()
}

/// Checks whether at least one readable/writable DRM render node (`/dev/dri/renderD*`) exists
/// without opening the device file (avoiding waking a runtime-suspended discrete GPU).
pub fn has_drm_render_node() -> bool {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let is_render = name.to_str().is_some_and(|n| n.starts_with("renderD"));
        is_render
            && rustix::fs::access(
                entry.path(),
                rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
            )
            .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_readiness_requires_all_four_capabilities() {
        let globals = vec![
            "ext_image_copy_capture_manager_v1".to_string(),
            "zwp_linux_dmabuf_v1".to_string(),
        ];
        let ready = evaluate_dmabuf_readiness(
            &globals,
            true,
            vec!["hevc_nvenc".into(), "av1_nvenc".into()],
        );
        assert!(ready.ready_for_zero_copy);
        assert!(ready.has_ext_image_copy_capture);
        assert!(ready.has_linux_dmabuf);

        let missing_dmabuf = evaluate_dmabuf_readiness(
            &["ext_image_copy_capture_manager_v1".into()],
            true,
            vec!["hevc_nvenc".into()],
        );
        assert!(!missing_dmabuf.ready_for_zero_copy);

        let missing_nvenc = evaluate_dmabuf_readiness(&globals, true, vec![]);
        assert!(!missing_nvenc.ready_for_zero_copy);

        let amd_vaapi = evaluate_dmabuf_readiness(&globals, true, vec!["hevc_vaapi".into()]);
        assert!(amd_vaapi.ready_for_zero_copy);
        assert!(amd_vaapi.nvenc_encoders.is_empty());
        assert_eq!(amd_vaapi.hw_encoders, vec!["hevc_vaapi".to_string()]);
    }
}
