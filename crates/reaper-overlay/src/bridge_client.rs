use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::Duration;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const STOP_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BridgeCapabilities {
    #[serde(default)]
    pub monitors: Vec<String>,
    #[serde(default)]
    pub bridge_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BridgeStatus {
    #[serde(default)]
    pub recording: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub active_project_id: Option<String>,
    #[serde(default)]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HyprWindowItem {
    pub address: String,
    pub class: String,
    pub title: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AudioDeviceItem {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BridgeAudioInventory {
    #[serde(default)]
    pub outputs: Vec<AudioDeviceItem>,
    #[serde(default)]
    pub inputs: Vec<AudioDeviceItem>,
    #[serde(default)]
    pub apps: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CameraDeviceItem {
    pub device: String,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BridgeCameraInventory {
    #[serde(default)]
    pub devices: Vec<CameraDeviceItem>,
}

#[derive(Debug, Clone, Copy, Deserialize, Default)]
pub struct BridgeAudioLevel {
    #[serde(default)]
    pub mic_level: f32,
    #[serde(default)]
    pub mic_peak: f32,
    #[serde(default)]
    pub mic_muted: bool,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct RegionRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartRecordPayload {
    pub source: String,
    pub fps: u32,
    pub audio: String,
    pub preset: String,
    pub display: Option<String>,
    pub window_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<RegionRect>,
    pub track_cursor: bool,
    pub auto_zoom: bool,
    pub webcam_enabled: bool,
    pub system_audio_device: Option<String>,
    pub mic_audio_device: Option<String>,
    pub app_audio: Option<String>,
    pub camera_device: Option<String>,
    /// The recording moves with the focused monitor (multi-monitor only).
    pub follow_monitor: bool,
    /// True because the overlay already hid pins and parked/hid the pill before calling start.
    pub overlay_managed: bool,
}

#[derive(Debug, Clone)]
pub struct BridgeClient {
    base_url: String,
    token: String,
    agent: ureq::Agent,
}

impl BridgeClient {
    pub fn from_env() -> Self {
        let port = std::env::var("REAPER_BRIDGE_PORT").unwrap_or_else(|_| "1421".into());
        let base_url = format!("http://127.0.0.1:{port}");
        let token = read_bridge_token();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build();
        Self {
            base_url,
            token,
            agent: config.into(),
        }
    }

    pub fn refresh_token(&mut self) {
        let latest = read_bridge_token();
        if !latest.is_empty() {
            self.token = latest;
        }
    }

    fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Option<T> {
        self.try_get_json(path).ok()
    }

    fn try_get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T, String> {
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.agent.get(&url);
        if !self.token.is_empty() {
            req = req.header("X-Reaper-Token", &self.token);
        }
        let mut resp = req
            .call()
            .map_err(|e| format!("bridge request failed: {e}"))?;
        resp.body_mut()
            .read_json::<T>()
            .map_err(|e| format!("invalid bridge response: {e}"))
    }

    fn post_json(&self, path: &str, body: &serde_json::Value) -> Result<serde_json::Value, String> {
        self.post_json_with_timeout(path, body, REQUEST_TIMEOUT)
    }

    fn post_json_with_timeout(
        &self,
        path: &str,
        body: &serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let url = format!("{}{}", self.base_url, path);
        let mut req = self
            .agent
            .post(&url)
            .config()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .header("Content-Type", "application/json");
        if !self.token.is_empty() {
            req = req.header("X-Reaper-Token", &self.token);
        }
        let mut resp = req
            .send_json(body)
            .map_err(|e| format!("bridge request failed: {e}"))?;
        let status = resp.status();
        let body = resp.body_mut().read_json::<serde_json::Value>();
        if !status.is_success() {
            return Err(body
                .ok()
                .and_then(|body| body.get("error")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("Bridge returned {status}")));
        }
        body.map_err(|e| format!("invalid bridge response: {e}"))
    }

    pub fn capabilities(&self) -> BridgeCapabilities {
        self.get_json("/api/capabilities").unwrap_or_default()
    }

    /// The recorder's state, or why it couldn't be read: a network hiccup is not the
    /// same as `recording: false`.
    pub fn status(&self) -> Result<BridgeStatus, String> {
        self.try_get_json("/api/status")
    }

    pub fn export_active(&self) -> Result<bool, String> {
        let status = self.try_get_json::<serde_json::Value>("/api/export/status")?;
        Ok(status["active"].as_bool().unwrap_or_default())
    }

    pub fn windows(&self) -> Vec<HyprWindowItem> {
        self.get_json("/api/windows").unwrap_or_default()
    }

    pub fn audio_inventory(&self) -> BridgeAudioInventory {
        self.get_json("/api/audio").unwrap_or_default()
    }

    pub fn cameras(&self) -> BridgeCameraInventory {
        self.get_json("/api/cameras").unwrap_or_default()
    }

    pub fn audio_level(&self, live: bool) -> Option<BridgeAudioLevel> {
        let path = if live {
            "/api/audio/level?live=1"
        } else {
            "/api/audio/level"
        };
        self.get_json(path)
    }

    pub fn scroll_stitch(&self, frames: &[String]) -> Result<serde_json::Value, String> {
        self.post_json_with_timeout(
            "/api/screenshot/scroll-stitch",
            &serde_json::json!({ "frames": frames }),
            STOP_TIMEOUT,
        )
    }

    pub fn start_recording(&self, payload: &StartRecordPayload) -> Result<BridgeStatus, String> {
        let val = serde_json::to_value(payload).map_err(|e| e.to_string())?;
        let resp = self.post_json_with_timeout("/api/record/start", &val, STOP_TIMEOUT)?;
        serde_json::from_value(resp).map_err(|e| e.to_string())
    }

    /// Stops the recording and returns the new video project's id, when the bridge names one.
    pub fn stop_recording(&self) -> Result<Option<String>, String> {
        let resp =
            self.post_json_with_timeout("/api/record/stop", &serde_json::json!({}), STOP_TIMEOUT)?;
        Ok(project_id_of(&resp))
    }

    pub fn set_paused(&self, paused: bool) -> Result<BridgeStatus, String> {
        let resp = self.post_json("/api/record/pause", &serde_json::json!({"paused": paused}))?;
        serde_json::from_value(resp).map_err(|e| e.to_string())
    }

    pub fn ocr_image(&self, image_path: &str) -> Result<String, String> {
        let resp = self.post_json(
            "/api/ocr",
            &serde_json::json!({
                "image_path": image_path,
                "copy": true,
            }),
        )?;
        Ok(resp
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string())
    }

    pub fn signal_catalog_change(&mut self) {
        self.refresh_token();
        // An empty open request refreshes the catalog without opening Studio or a project.
        let _ = self.post_json("/api/studio/open", &serde_json::json!({}));
    }

    pub fn register_screenshot(&mut self, project: &serde_json::Value) -> Result<(), String> {
        self.refresh_token();
        self.post_json("/api/projects", project).map(|_| ())
    }

    pub fn take_screenshot(
        &self,
        source: &str,
        display: Option<&str>,
        window_address: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        self.post_json(
            "/api/screenshot",
            &serde_json::json!({
                "source": source,
                "display": display,
                "window_address": window_address,
                "copy_raw": true,
            }),
        )
    }
}

/// A project id the bridge answered with, kept only if it is a plain token
/// (`[A-Za-z0-9_-]`, at most 96 long) safe to hand to `reaper studio --project`.
pub fn project_id_of(resp: &serde_json::Value) -> Option<String> {
    let id = ["project_id", "id"]
        .iter()
        .find_map(|key| resp.get(key)?.as_str())?;
    valid_project_id(id).then(|| id.to_owned())
}

pub fn valid_project_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether one more failed status poll should still be read as "recording": a single
/// transient failure (up to `MAX_STATUS_MISSES` in a row) never takes the Stop control away.
pub const MAX_STATUS_MISSES: u32 = 6;

pub fn runtime_dir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    let dir = base.join("reaper");
    let _ = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir);
    dir
}

fn read_bridge_token() -> String {
    if let Ok(t) = std::env::var("REAPER_BRIDGE_TOKEN") {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let path = runtime_dir().join("bridge.token");
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_reply_yields_only_safe_project_ids() {
        let id = |v: serde_json::Value| project_id_of(&v);
        assert_eq!(
            id(serde_json::json!({"id": "vid-1733-abc", "kind": "video"})).as_deref(),
            Some("vid-1733-abc")
        );
        assert_eq!(
            id(serde_json::json!({"project_id": "vid_2"})).as_deref(),
            Some("vid_2")
        );
        assert_eq!(id(serde_json::json!({"id": "a\"}; rm -rf ~"})), None);
        assert_eq!(id(serde_json::json!({"id": "../x"})), None);
        assert_eq!(id(serde_json::json!({"id": ""})), None);
        assert_eq!(id(serde_json::json!({})), None);
    }

    #[test]
    fn start_payload_carries_follow_monitor() -> Result<(), serde_json::Error> {
        let payload = StartRecordPayload {
            source: "screen".into(),
            fps: 60,
            audio: "both".into(),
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
            follow_monitor: true,
            overlay_managed: true,
        };
        let v = serde_json::to_value(&payload)?;
        assert_eq!(v["follow_monitor"], serde_json::Value::Bool(true));
        assert_eq!(v["overlay_managed"], serde_json::Value::Bool(true));
        Ok(())
    }
}
