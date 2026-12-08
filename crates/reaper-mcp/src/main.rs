use reaper_core::ai_cut::{
    analyze_video_project, apply_agent_patch, transcribe_video_project, AgentVideoPatch,
    AnalyzeOptions,
};
use reaper_core::bundle;
use reaper_core::export::{export_video, ExportOptions, ExportPreset};
use reaper_core::project::{
    list_projects_full, load_project, load_project_telemetry, media_dir, new_id, projects_dir,
    save_project_cas, validate_project_id, write_file_durable, ReaperProject, VideoProject,
};
use reaper_core::telemetry::{generate_auto_zooms, CursorSample, KeystrokeEvent, TelemetrySidecar};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RpcRequest {
    #[serde(default)]
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecretFinding {
    pub kind: String,
    pub preview: String,
}

/// Pure local secret/PII scanner over OCR text (runs before any frame is shared with a cloud model).
pub fn scan_text_for_secrets(text: &str) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    let prefixes: &[(&str, &str)] = &[
        ("sk-", "openai_or_stripe_key"),
        ("ghp_", "github_pat"),
        ("gho_", "github_oauth_token"),
        ("ghs_", "github_app_token"),
        ("github_pat_", "github_fine_pat"),
        ("glpat-", "gitlab_pat"),
        ("npm_", "npm_token"),
        ("hf_", "huggingface_token"),
        ("AKIA", "aws_access_key"),
        ("AIza", "google_api_key"),
        ("xoxb-", "slack_bot_token"),
        ("xoxp-", "slack_user_token"),
        ("xapp-", "slack_app_token"),
        ("eyJ", "jwt_token"),
    ];
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("BEGIN") && trimmed.contains("PRIVATE KEY") {
            findings.push(SecretFinding {
                kind: "private_key_pem".into(),
                preview: "-----BEGIN ... PRIVATE KEY-----".into(),
            });
            continue;
        }
        for tok in trimmed.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '=' | ':' | '"' | '\'' | ',' | ';' | '(' | ')' | '{' | '}'
                )
        }) {
            let clean = tok.trim();
            if clean.len() < 16 {
                continue;
            }
            for &(pfx, kind) in prefixes {
                if clean.starts_with(pfx) {
                    findings.push(SecretFinding {
                        kind: kind.into(),
                        preview: format!("{pfx}***({} chars)", clean.len()),
                    });
                    break;
                }
            }
        }
    }
    findings
}

fn ocr_file_with_bin(bin: &str, path: &Path) -> Result<String, String> {
    let out = Command::new(bin)
        .arg(path)
        .arg("stdout")
        .arg("--psm")
        .arg("3")
        .output()
        .map_err(|e| format!("{bin} failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("{bin} exited with status {}", out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The path handed back for a scanned image. An image that failed the scan
/// (a secret was found, or OCR could not run) is withheld unless the caller
/// passes `allow_unsafe: true`, so it cannot reach a cloud model by default.
fn released_path(path: &Path, safe: bool, allow_unsafe: bool) -> Value {
    if safe || allow_unsafe {
        json!(path.to_string_lossy())
    } else {
        Value::Null
    }
}

fn scan_image_fail_closed(bin: &str, path: &Path) -> (Vec<SecretFinding>, Option<String>, bool) {
    match ocr_file_with_bin(bin, path) {
        Ok(txt) => {
            let findings = scan_text_for_secrets(&txt);
            let safe = findings.is_empty();
            (findings, None, safe)
        }
        Err(err) => (Vec::new(), Some(err), false),
    }
}

fn merge_cuts(existing: &[[u64; 2]], added: &[[u64; 2]]) -> Vec<[u64; 2]> {
    let mut all: Vec<[u64; 2]> = existing
        .iter()
        .chain(added.iter())
        .copied()
        .filter(|[a, b]| b > a)
        .collect();
    all.sort_by_key(|[a, b]| (*a, *b));
    let mut merged: Vec<[u64; 2]> = Vec::with_capacity(all.len());
    for [a, b] in all {
        if let Some(last) = merged.last_mut() {
            if a <= last[1] {
                if b > last[1] {
                    last[1] = b;
                }
                continue;
            }
        }
        merged.push([a, b]);
    }
    merged
}

struct ContactSheetResult {
    sheet_path: PathBuf,
    findings: Vec<SecretFinding>,
    scan_error: Option<String>,
    safe_for_cloud_vision: bool,
    sampled_frames: usize,
}

fn render_contact_sheet_and_scan(
    vp: &VideoProject,
    cols: u32,
    rows: u32,
) -> Result<ContactSheetResult, String> {
    let cols = cols.clamp(1, 6);
    let rows = rows.clamp(1, 4);
    let total = (cols * rows).max(1);
    let safe_id = validate_project_id(&vp.id)?;
    let video_path = Path::new(&vp.video_path);
    let out_path = media_dir().join(format!("{safe_id}.contact-sheet.png"));

    let tmp_dir = std::env::temp_dir().join(format!("reaper-mcp-sheet-{}", new_id("tmp")));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&tmp_dir)
        .map_err(|e| format!("failed to create temp dir: {e}"))?;
    struct CleanupDir(PathBuf);
    impl Drop for CleanupDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = CleanupDir(tmp_dir.clone());

    let start_ms = vp.trim.start_ms.min(vp.duration_ms);
    let end_ms = vp
        .trim
        .end_ms
        .max(start_ms.saturating_add(250))
        .min(vp.duration_ms.max(start_ms.saturating_add(250)));
    let span_ms = end_ms.saturating_sub(start_ms).max(1);

    let mut extracted: Vec<PathBuf> = Vec::with_capacity(total as usize);
    let mut findings: Vec<SecretFinding> = Vec::new();
    let mut scan_error: Option<String> = None;

    for i in 0..total {
        let frac = if total == 1 {
            0.5
        } else {
            (i as f64 + 0.5) / total as f64
        };
        let ts_s = (start_ms as f64 + span_ms as f64 * frac) / 1000.0;
        let frame_path = tmp_dir.join(format!("frame_{:02}.png", i + 1));
        let ok = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-ss",
                &format!("{ts_s:.3}"),
                "-i",
            ])
            .arg(video_path)
            .args(["-frames:v", "1"])
            .arg(&frame_path)
            .status()
            .is_ok_and(|s| s.success());
        if ok && frame_path.exists() {
            let (f, err, _) = scan_image_fail_closed("tesseract", &frame_path);
            findings.extend(f);
            if scan_error.is_none() && err.is_some() {
                scan_error = err;
            }
            extracted.push(frame_path);
        }
    }

    if extracted.is_empty() {
        return Err(format!(
            "could not extract frames for {total}-frame contact sheet"
        ));
    }

    let sampled_frames = extracted.len();
    let tile_filter = format!("scale=480:-2,tile={cols}x{rows}");
    let pattern = tmp_dir.join("frame_%02d.png");
    let st = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-framerate", "1", "-i"])
        .arg(&pattern)
        .args(["-frames:v", "1", "-vf", &tile_filter])
        .arg(&out_path)
        .status()
        .map_err(|e| format!("ffmpeg contact sheet tile failed: {e}"))?;

    if !st.success() || !out_path.exists() {
        return Err(format!("could not render {total}-frame contact sheet"));
    }
    let safe = scan_error.is_none() && findings.is_empty();
    Ok(ContactSheetResult {
        sheet_path: out_path,
        findings,
        scan_error,
        safe_for_cloud_vision: safe,
        sampled_frames,
    })
}

fn bridge_port() -> u16 {
    std::env::var("REAPER_BRIDGE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1421)
}

fn bridge_token() -> Option<String> {
    if let Ok(tok) = std::env::var("REAPER_BRIDGE_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
    let path = PathBuf::from(runtime).join("reaper/bridge.token");
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

enum BridgeCall {
    Unavailable,
    Ok(Value),
    Err(String),
}

fn bridge_request(
    method: &str,
    path: &str,
    body: Option<&Value>,
    if_match: Option<u64>,
    timeout: Duration,
) -> BridgeCall {
    let Some(token) = bridge_token() else {
        return BridgeCall::Unavailable;
    };
    let port = bridge_port();
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(350)) else {
        return BridgeCall::Unavailable;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let payload = body.map(|v| serde_json::to_string(v).unwrap_or_default());
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Reaper-Token: {token}\r\nConnection: close\r\n"
    );
    if let Some(rev) = if_match {
        req.push_str(&format!("If-Match: \"{rev}\"\r\n"));
    }
    if let Some(ref b) = payload {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n\r\n{b}", b.len()));
    } else {
        req.push_str("\r\n");
    }
    if stream.write_all(req.as_bytes()).is_err() {
        return BridgeCall::Unavailable;
    }
    let mut raw = Vec::new();
    if stream.read_to_end(&mut raw).is_err() {
        return BridgeCall::Err("bridge response timed out or failed".into());
    }
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return BridgeCall::Err("malformed bridge HTTP response".into());
    };
    let head = String::from_utf8_lossy(&raw[..split]);
    let resp_body = &raw[split + 4..];
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);
    let is_chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    let decoded_body = if is_chunked {
        String::from_utf8_lossy(&decode_chunked_body(resp_body)).into_owned()
    } else {
        String::from_utf8_lossy(resp_body).into_owned()
    };
    let parsed: Value = serde_json::from_str(decoded_body.trim())
        .unwrap_or_else(|_| json!({"raw": decoded_body.trim()}));
    if (200..300).contains(&status) {
        BridgeCall::Ok(parsed)
    } else {
        let msg = parsed["error"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("bridge returned HTTP {status}"));
        BridgeCall::Err(msg)
    }
}

/// Joins an HTTP/1.1 chunked body. Works on bytes: a chunk boundary can fall inside a
/// multi-byte UTF-8 character.
fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") {
        let Some(len) = std::str::from_utf8(&rest[..eol])
            .ok()
            .and_then(|h| usize::from_str_radix(h.trim(), 16).ok())
        else {
            break;
        };
        let after = &rest[eol + 2..];
        if len == 0 || after.len() < len {
            break;
        }
        out.extend_from_slice(&after[..len]);
        rest = after[len..].strip_prefix(b"\r\n").unwrap_or(&after[len..]);
    }
    out
}

fn project_brief_json(vp: &VideoProject) -> Value {
    let tel_samples = load_project_telemetry(&projects_dir(), &vp.id)
        .ok()
        .flatten()
        .map(|t| {
            (
                t.samples.len(),
                t.samples
                    .iter()
                    .filter(|s| s.clicked && s.button.as_deref() != Some("dwell"))
                    .count(),
                t.keystrokes.len(),
            )
        })
        .unwrap_or((0, 0, 0));
    json!({
        "id": vp.id,
        "revision": vp.revision,
        "title": vp.title,
        "created_at": vp.created_at,
        "resolution": format!("{}x{}@{}fps", vp.width, vp.height, vp.fps),
        "duration_ms": vp.duration_ms,
        "trim": vp.trim,
        "aspect": vp.frame.aspect,
        "reframe": if vp.frame.reframe == "follow" { "follow" } else { "fit" },
        "format": vp.format,
        "transition": vp.transition,
        "zoom_count": vp.zooms.len(),
        "chapter_count": vp.chapters.len(),
        "caption_count": vp.captions.len(),
        "show_captions": vp.show_captions,
        "caption_preset": vp.caption_style.preset,
        "audio_tracks": vp.audio_tracks,
        "has_webcam": vp.webcam_path.is_some(),
        "monitor_count": vp.monitor_tracks.len().max(1),
        "telemetry": {
            "samples": tel_samples.0,
            "clicks": tel_samples.1,
            "keystrokes": tel_samples.2,
        }
    })
}

fn resource_definitions() -> Value {
    json!([
        {
            "uri": "reaper://projects",
            "name": "Project Catalog",
            "description": "Compact list of all Reaper video and screenshot projects.",
            "mimeType": "application/json"
        },
        {
            "uri": "reaper://capabilities",
            "name": "Reaper Capabilities",
            "description": "Bridge connectivity, export status, and recording status.",
            "mimeType": "application/json"
        }
    ])
}

fn resource_template_definitions() -> Value {
    json!([
        {
            "uriTemplate": "reaper://projects/{id}/brief",
            "name": "Video Project Brief",
            "description": "Compact token-efficient editorial brief for a Reaper video project.",
            "mimeType": "application/json"
        },
        {
            "uriTemplate": "reaper://projects/{id}/edl",
            "name": "Video Project EDL",
            "description": "Edit decision list (trim, cuts, speed ramps, zooms, chapters) for a project.",
            "mimeType": "application/json"
        }
    ])
}

/// A protocol failure: a JSON-RPC error code and its message.
type RpcError = (i64, String);

const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const PARSE_ERROR: i64 = -32700;
const RESOURCE_NOT_FOUND: i64 = -32002;

/// A saved project a resource names, or why it can't be read: a missing project (or an id
/// that can't name one) is `Resource not found`, anything else an internal error.
fn load_resource_video(dir: &Path, id: &str, uri: &str) -> Result<VideoProject, RpcError> {
    match load_project(dir, id) {
        Ok(ReaperProject::Video(vp)) => Ok(vp),
        Ok(ReaperProject::Screenshot(_)) => Err((
            RESOURCE_NOT_FOUND,
            format!("Resource not found: {uri} (project is not a video project)"),
        )),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
            ) =>
        {
            Err((RESOURCE_NOT_FOUND, format!("Resource not found: {uri}")))
        }
        Err(e) => Err((INTERNAL_ERROR, e.to_string())),
    }
}

fn read_resource(uri: &str) -> Result<Value, RpcError> {
    let pdir = projects_dir();
    if uri == "reaper://projects" {
        let items: Vec<Value> = list_projects_full(&pdir)
            .into_iter()
            .map(|p| match p {
                ReaperProject::Video(v) => project_brief_json(&v),
                ReaperProject::Screenshot(s) => json!({
                    "id": s.id,
                    "kind": "screenshot",
                    "revision": s.revision,
                    "title": s.title,
                    "resolution": format!("{}x{}", s.width, s.height),
                }),
            })
            .collect();
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string_pretty(&items).unwrap_or_default()
            }]
        }));
    }
    if uri == "reaper://capabilities" {
        let status = match bridge_request("GET", "/api/status", None, None, Duration::from_secs(2))
        {
            BridgeCall::Ok(v) => json!({"bridge_connected": true, "recording_status": v}),
            _ => json!({"bridge_connected": false}),
        };
        return Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": serde_json::to_string_pretty(&status).unwrap_or_default()
            }]
        }));
    }
    if let Some(rest) = uri.strip_prefix("reaper://projects/") {
        if let Some(id) = rest.strip_suffix("/brief") {
            let vp = load_resource_video(&pdir, id, uri)?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&project_brief_json(&vp)).unwrap_or_default()
                }]
            }));
        }
        if let Some(id) = rest.strip_suffix("/edl") {
            let vp = load_resource_video(&pdir, id, uri)?;
            let edl = json!({
                "id": vp.id,
                "revision": vp.revision,
                "duration_ms": vp.duration_ms,
                "trim": vp.trim,
                "zooms": vp.zooms,
                "chapters": vp.chapters,
                "transition": vp.transition,
            });
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": serde_json::to_string_pretty(&edl).unwrap_or_default()
                }]
            }));
        }
    }
    Err((RESOURCE_NOT_FOUND, format!("Resource not found: {uri}")))
}

fn prompt_definitions() -> Value {
    json!([
        {
            "name": "polish-product-demo",
            "description": "End-to-end launch-video polish: inspect brief, trim silences, generate click zooms, transcribe captions, check for secrets, and start export.",
            "arguments": [
                { "name": "project_id", "description": "Reaper video project ID", "required": true }
            ]
        },
        {
            "name": "cut-for-vertical-short",
            "description": "Reframe a desktop demo into a 9:16 vertical short that follows the cursor and zooms (Follow framing) with bold captions.",
            "arguments": [
                { "name": "project_id", "description": "Reaper video project ID", "required": true }
            ]
        }
    ])
}

fn get_prompt(name: &str, args: &Value) -> Result<Value, String> {
    let pid = args["project_id"].as_str().unwrap_or("<project_id>");
    match name {
        "polish-product-demo" => Ok(json!({
            "description": "Polish a product demo in Reaper",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": format!(
                        "Polish Reaper project `{pid}`:\n1. Read resource `reaper://projects/{pid}/brief`.\n2. Run `reaper_analyze_silences` with `apply: true`.\n3. Run `reaper_auto_zoom` if click telemetry exists.\n4. Run `reaper_transcribe` to generate timed captions.\n5. Run `reaper_render_contact_sheet` to verify framing and check `safe_for_cloud_vision`.\n6. Start export via `reaper_export_video` (`preset: \"sharp\"`, `async: true`) and poll `reaper_export_status`."
                    )
                }
            }]
        })),
        "cut-for-vertical-short" => Ok(json!({
            "description": "Reframe a Reaper recording into a 9:16 vertical short",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": format!(
                        "Convert Reaper project `{pid}` into a punchy 9:16 vertical short:\n1. Read `reaper://projects/{pid}/brief`.\n2. Patch `frame` with `aspect: \"9:16\"`, `reframe: \"follow\"`, `format: \"shorts\"`, `padding: 0`, and `caption_style` with `preset: \"bold\"`, `position: \"center\"`.\n3. Run `reaper_analyze_silences` (`apply: true`) and `reaper_transcribe`.\n4. Inspect a midpoint frame via `reaper_render_frame`.\n5. Start export via `reaper_export_video` (`preset: \"share\"`, `async: true`)."
                    )
                }
            }]
        })),
        _ => Err(format!("unknown prompt: {name}")),
    }
}

/// MCP tool annotations: `(read_only, destructive, idempotent)`; every tool is local, so
/// none reaches an open world.
fn annotations(read_only: bool, destructive: bool, idempotent: bool) -> Value {
    json!({
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": false,
    })
}

fn tool_definitions() -> Value {
    let project_id = json!({ "type": "string", "description": "Saved Reaper project id (from reaper_list_projects or reaper://projects)." });
    let video_id = json!({ "type": "string", "description": "Saved Reaper video project id (from reaper_list_projects or reaper://projects)." });
    let expected_revision = json!({
        "type": "integer",
        "minimum": 0,
        "description": "Compare-and-swap guard: the project `revision` you last read. A stale value fails the edit instead of overwriting newer work."
    });
    let allow_unsafe = json!({
        "type": "boolean",
        "description": "Return the path even when the secret scan failed. Only for local viewing; never send such an image to a cloud model."
    });
    let empty = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    let read_only = annotations(true, false, true);
    json!([
        {
            "name": "reaper_list_projects",
            "title": "List projects",
            "description": "List all saved Reaper video and screenshot projects on disk.",
            "inputSchema": empty,
            "outputSchema": {
                "type": "object",
                "properties": {
                    "count": { "type": "integer", "minimum": 0 },
                    "projects": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["count", "projects"]
            },
            "annotations": read_only
        },
        {
            "name": "reaper_get_project",
            "title": "Get project",
            "description": "Load a Reaper project's full JSON metadata (timeline, zooms, cuts, chapters, backdrop, audio mix) and its current `revision`.",
            "inputSchema": {
                "type": "object",
                "properties": { "project_id": project_id },
                "required": ["project_id"]
            },
            "annotations": read_only
        },
        {
            "name": "reaper_patch_project",
            "title": "Patch video project",
            "description": "Apply a structured edit patch (cuts, zooms, chapters, backdrop, transition, speed, frame, captions) to a video project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "patch": { "type": "object", "description": "Fields to change, e.g. `cuts`, `trim_start_ms`, `trim_end_ms`, `zooms`, `chapters`, `backdrop`, `transition`, `frame`, `speed_ramps`, `captions`. Omitted fields stay as they are." },
                    "expected_revision": expected_revision
                },
                "required": ["project_id", "patch"]
            },
            "annotations": annotations(false, true, false)
        },
        {
            "name": "reaper_analyze_silences",
            "title": "Find silences and chapters",
            "description": "Detect silent pauses and chapters in a recorded video project, optionally applying the pauses as cuts (merged with existing cuts).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "apply": { "type": "boolean", "description": "Save the detected pauses as cuts (and chapters when the project has none). Default false: report only." },
                    "expected_revision": expected_revision
                },
                "required": ["project_id"]
            },
            "annotations": annotations(false, false, true)
        },
        {
            "name": "reaper_render_contact_sheet",
            "title": "Render contact sheet",
            "description": "Render a grid contact sheet PNG of a video project (3x2 by default) and run a local OCR secret scan on it. The path is withheld when the scan finds a secret or cannot run, unless allow_unsafe is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "cols": { "type": "integer", "description": "Columns of sampled frames (1-6, default 3)." },
                    "rows": { "type": "integer", "description": "Rows of sampled frames (1-4, default 2)." },
                    "allow_unsafe": allow_unsafe
                },
                "required": ["project_id"]
            },
            "annotations": annotations(false, false, true)
        },
        {
            "name": "reaper_scan_secrets",
            "title": "Scan image for secrets",
            "description": "Run local Tesseract OCR and a secret-pattern scan on an image inside Reaper's media directory. Fails closed: an OCR error reports safe_for_cloud_vision false.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image_path": { "type": "string", "description": "Absolute path of an image inside Reaper's media directory." }
                },
                "required": ["image_path"]
            },
            "annotations": read_only
        },
        {
            "name": "reaper_write_demo_script",
            "title": "Write demo script",
            "description": "Agent-directed demos: write scripted cursor positions, clicks, and keystrokes into a video project's telemetry (replacing earlier scripted telemetry) and regenerate its auto-zooms.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "samples": { "type": "array", "items": { "type": "object" }, "description": "Cursor samples `{t_ms, x, y, clicked?, button?}`; x and y are 0-1 fractions of the frame." },
                    "keystrokes": { "type": "array", "items": { "type": "object" }, "description": "Keystroke events `{t_ms, label}` shown as on-screen keys." },
                    "zoom_scale": { "type": "number", "description": "Zoom factor for the regenerated click zooms (default 2.0)." },
                    "expected_revision": expected_revision
                },
                "required": ["project_id", "samples"]
            },
            "annotations": annotations(false, true, true)
        },
        {
            "name": "reaper_export_video",
            "title": "Export video",
            "description": "Export a Reaper video project with the compositor and Studio audio mix. Set async:true to start in the background and poll via reaper_export_status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "preset": { "type": "string", "enum": ["share", "sharp", "showcase", "gif"], "description": "Encoding preset (default share)." },
                    "fps": { "type": "integer", "description": "Output frame rate (default: the recording's)." },
                    "max_height": { "type": "integer", "description": "Largest output height in pixels." },
                    "max_size_mb": { "type": "number", "exclusiveMinimum": 0, "description": "Target file size cap in megabytes." },
                    "output_name": { "type": "string", "description": "Output file name (without directory)." },
                    "async": { "type": "boolean", "description": "Start in the background and return at once (needs reaper-bridge)." },
                    "expected_revision": expected_revision
                },
                "required": ["project_id"]
            },
            "annotations": annotations(false, false, false)
        },
        {
            "name": "reaper_transcribe",
            "title": "Transcribe captions",
            "description": "Run local speech-to-text (voxtype / whisper-cli) on a video project and publish timed captions, replacing its caption track.",
            "inputSchema": {
                "type": "object",
                "properties": { "project_id": video_id },
                "required": ["project_id"]
            },
            "annotations": annotations(false, true, true)
        },
        {
            "name": "reaper_auto_zoom",
            "title": "Generate auto-zooms",
            "description": "Regenerate non-overlapping auto-zoom keyframes from recorded click telemetry, replacing the project's zooms.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "scale": { "type": "number", "description": "Zoom factor (1.2-4.0, default 1.65)." },
                    "expected_revision": expected_revision
                },
                "required": ["project_id"]
            },
            "annotations": annotations(false, true, true)
        },
        {
            "name": "reaper_render_frame",
            "title": "Render frame",
            "description": "Extract a single frame PNG at t_ms from a video project and run a local fail-closed OCR secret scan. The path is withheld when the scan finds a secret or cannot run, unless allow_unsafe is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": video_id,
                    "t_ms": { "type": "integer", "minimum": 0, "description": "Timestamp in milliseconds (default: the midpoint)." },
                    "allow_unsafe": allow_unsafe
                },
                "required": ["project_id"]
            },
            "annotations": annotations(false, false, true)
        },
        {
            "name": "reaper_export_status",
            "title": "Export status",
            "description": "Read current background export progress, outcome, or output path from reaper-bridge.",
            "inputSchema": empty,
            "annotations": read_only
        },
        {
            "name": "reaper_export_cancel",
            "title": "Cancel export",
            "description": "Cancel an active export running on reaper-bridge.",
            "inputSchema": empty,
            "annotations": annotations(false, true, true)
        },
        {
            "name": "reaper_record_status",
            "title": "Recording status",
            "description": "Read live recording, pause, and replay buffer status from reaper-bridge.",
            "inputSchema": empty,
            "annotations": read_only
        },
        {
            "name": "reaper_inspect_capture",
            "title": "Inspect capture",
            "description": "Inspect one capture in a single read: its .reapercap manifest (kind, media, dims, created_at) plus the OCR text, narrated notes, chapters and captions that go with it. `target` is a .reapercap file, a screenshot or video path, or a saved project id. With `write`, keeps a .reapercap manifest beside the media.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "A .reapercap file, a screenshot or video path, or a saved project id." },
                    "write": { "type": "boolean", "description": "Write a .reapercap manifest beside the media when it has none (default false)." }
                },
                "required": ["target"]
            },
            "annotations": annotations(false, false, true)
        },
        {
            "name": "reaper_add_note",
            "title": "Add note",
            "description": "Drop a timestamped chapter, note, todo or marker into the take recording now (at its current moment), or into a saved recording with project_id and ts_ms.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The note's text." },
                    "kind": { "type": "string", "enum": ["chapter", "note", "todo", "marker"], "description": "What the note is (default note)." },
                    "project_id": { "type": "string", "description": "A saved recording to annotate instead of the live take." },
                    "ts_ms": { "type": "integer", "minimum": 0, "description": "Timestamp in the saved recording, in milliseconds." }
                }
            },
            "annotations": annotations(false, false, false)
        },
        {
            "name": "reaper_list_notes",
            "title": "List notes",
            "description": "List the narrated notes and chapter markers of the take recording now, or of a saved recording by project_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "description": "A saved recording; omit for the live take." }
                }
            },
            "annotations": read_only
        }
    ])
}

fn load_video_for_edit(dir: &Path, id: &str, args: &Value) -> Result<VideoProject, String> {
    let ReaperProject::Video(video) = load_project(dir, id).map_err(|e| e.to_string())? else {
        return Err("project is not a video project".into());
    };
    if let Some(expected) = args.get("expected_revision") {
        let expected = expected
            .as_u64()
            .ok_or("expected_revision must be a nonnegative integer")?;
        if expected != video.revision {
            return Err(format!(
                "stale project revision (current revision: {})",
                video.revision
            ));
        }
    }
    Ok(video)
}

fn save_video_edit(dir: &Path, video: VideoProject) -> Result<ReaperProject, String> {
    let revision = video.revision;
    save_project_cas(dir, &ReaperProject::Video(video), Some(revision)).map_err(|e| e.to_string())
}

fn call_tool(name: &str, args: &Value) -> Result<Value, String> {
    let pdir = projects_dir();
    match name {
        "reaper_list_projects" => {
            let list = list_projects_full(&pdir);
            serde_json::to_value(list).map_err(|e| e.to_string())
        }
        "reaper_get_project" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let proj = load_project(&pdir, id).map_err(|e| e.to_string())?;
            serde_json::to_value(proj).map_err(|e| e.to_string())
        }
        "reaper_patch_project" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let safe_id = validate_project_id(id)?;
            let expected_rev = args.get("expected_revision").and_then(|v| v.as_u64());
            match bridge_request(
                "POST",
                &format!("/api/projects/{safe_id}/patch"),
                Some(&args["patch"]),
                expected_rev,
                Duration::from_secs(15),
            ) {
                BridgeCall::Ok(v) => return Ok(v),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable => {}
            }
            let patch: AgentVideoPatch =
                serde_json::from_value(args["patch"].clone()).map_err(|e| e.to_string())?;
            let mut vp = load_video_for_edit(&pdir, id, args)?;
            apply_agent_patch(&mut vp, patch);
            let saved = save_video_edit(&pdir, vp)?;
            let ReaperProject::Video(video) = saved else {
                return Err("saved project is not a video project".into());
            };
            serde_json::to_value(video).map_err(|e| e.to_string())
        }
        "reaper_analyze_silences" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let safe_id = validate_project_id(id)?;
            let apply = args["apply"].as_bool().unwrap_or(false);
            let expected_rev = args.get("expected_revision").and_then(|v| v.as_u64());
            match bridge_request(
                "POST",
                &format!("/api/projects/{safe_id}/analyze"),
                Some(&json!({ "apply": apply })),
                expected_rev,
                Duration::from_secs(60),
            ) {
                BridgeCall::Ok(v) => return Ok(v),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable => {}
            }
            let mut vp = load_video_for_edit(&pdir, id, args)?;
            let rep = analyze_video_project(
                &vp,
                &AnalyzeOptions {
                    apply,
                    ..Default::default()
                },
            )?;
            if apply {
                let added: Vec<[u64; 2]> =
                    rep.cuts.iter().map(|c| [c.start_ms, c.end_ms]).collect();
                vp.trim.cuts = merge_cuts(&vp.trim.cuts, &added);
                if vp.chapters.is_empty() {
                    vp.chapters = rep.chapters.clone();
                }
                save_video_edit(&pdir, vp)?;
            }
            serde_json::to_value(rep).map_err(|e| e.to_string())
        }
        "reaper_render_contact_sheet" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let cols = args["cols"].as_u64().unwrap_or(3) as u32;
            let rows = args["rows"].as_u64().unwrap_or(2) as u32;
            let ReaperProject::Video(vp) = load_project(&pdir, id).map_err(|e| e.to_string())?
            else {
                return Err("project is not a video project".into());
            };
            let res = render_contact_sheet_and_scan(&vp, cols, rows)?;
            let allow_unsafe = args["allow_unsafe"].as_bool().unwrap_or(false);
            Ok(json!({
                "contact_sheet_path": released_path(&res.sheet_path, res.safe_for_cloud_vision, allow_unsafe),
                "withheld": !res.safe_for_cloud_vision && !allow_unsafe,
                "sampled_frames": res.sampled_frames,
                "scan_scope": "sampled_frames_only",
                "secret_warnings": res.findings,
                "scan_error": res.scan_error,
                "safe_for_cloud_vision": res.safe_for_cloud_vision,
            }))
        }
        "reaper_render_frame" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let safe_id = validate_project_id(id)?;
            let ReaperProject::Video(vp) = load_project(&pdir, id).map_err(|e| e.to_string())?
            else {
                return Err("project is not a video project".into());
            };
            let t_ms = args["t_ms"]
                .as_u64()
                .unwrap_or(vp.duration_ms / 2)
                .min(vp.duration_ms);
            let frame_path = match bridge_request(
                "POST",
                &format!("/api/projects/{safe_id}/render-frame"),
                Some(&json!({ "t_ms": t_ms })),
                None,
                Duration::from_secs(20),
            ) {
                BridgeCall::Ok(v) => PathBuf::from(v["frame_path"].as_str().unwrap_or_default()),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable => reaper_core::export::extract_source_frame(&vp, t_ms)?,
            };
            let (findings, scan_error, safe) = scan_image_fail_closed("tesseract", &frame_path);
            let allow_unsafe = args["allow_unsafe"].as_bool().unwrap_or(false);
            Ok(json!({
                "frame_path": released_path(&frame_path, safe, allow_unsafe),
                "withheld": !safe && !allow_unsafe,
                "t_ms": t_ms,
                "composited": false,
                "note": "the recording's own frame, before framing, zooms, camera and captions",
                "secret_warnings": findings,
                "scan_error": scan_error,
                "safe_for_cloud_vision": safe,
            }))
        }
        "reaper_transcribe" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let safe_id = validate_project_id(id)?;
            match bridge_request(
                "POST",
                &format!("/api/projects/{safe_id}/transcribe"),
                Some(&json!({})),
                None,
                Duration::from_secs(180),
            ) {
                BridgeCall::Ok(v) => return Ok(v),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable => {}
            }
            let mut vp = load_video_for_edit(&pdir, id, args)?;
            let cues = transcribe_video_project(&vp)?;
            if cues.is_empty() {
                return Err("No speech was recognized".into());
            }
            vp.captions = cues.clone();
            vp.show_captions = true;
            let saved = save_video_edit(&pdir, vp)?;
            Ok(json!({ "captions": cues, "revision": saved.revision() }))
        }
        "reaper_auto_zoom" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let safe_id = validate_project_id(id)?;
            let scale = args["scale"].as_f64().unwrap_or(1.65).clamp(1.2, 4.0);
            let expected_rev = args.get("expected_revision").and_then(|v| v.as_u64());
            match bridge_request(
                "POST",
                &format!("/api/projects/{safe_id}/auto-zoom"),
                Some(&json!({ "scale": scale })),
                expected_rev,
                Duration::from_secs(15),
            ) {
                BridgeCall::Ok(v) => return Ok(v),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable => {}
            }
            let mut vp = load_video_for_edit(&pdir, id, args)?;
            let samples = load_project_telemetry(&pdir, &vp.id)
                .ok()
                .flatten()
                .map(|t| t.samples)
                .unwrap_or_default();
            vp.zooms = generate_auto_zooms(&samples, vp.duration_ms, scale);
            let saved = save_video_edit(&pdir, vp)?;
            serde_json::to_value(saved).map_err(|e| e.to_string())
        }
        "reaper_scan_secrets" => {
            let raw_path = args["image_path"]
                .as_str()
                .ok_or_else(|| "image_path required".to_string())?;
            let canon_media = media_dir().canonicalize().unwrap_or_else(|_| media_dir());
            let safe = Path::new(raw_path)
                .canonicalize()
                .ok()
                .filter(|p| p.starts_with(&canon_media))
                .ok_or_else(|| "image_path must be inside Reaper media directory".to_string())?;
            let (findings, scan_error, is_safe) = scan_image_fail_closed("tesseract", &safe);
            Ok(json!({
                "image_path": safe.to_string_lossy(),
                "findings": findings,
                "scan_error": scan_error,
                "safe_for_cloud_vision": is_safe,
            }))
        }
        "reaper_write_demo_script" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let safe_id = validate_project_id(id)?;
            let expected_rev = args.get("expected_revision").and_then(|v| v.as_u64());
            match bridge_request(
                "POST",
                &format!("/api/projects/{safe_id}/demo-script"),
                Some(args),
                expected_rev,
                Duration::from_secs(15),
            ) {
                BridgeCall::Ok(v) => return Ok(v),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable => {}
            }
            let mut samples: Vec<CursorSample> =
                serde_json::from_value(args["samples"].clone()).map_err(|e| e.to_string())?;
            let mut keystrokes: Vec<KeystrokeEvent> = if args["keystrokes"].is_array() {
                serde_json::from_value(args["keystrokes"].clone()).map_err(|e| e.to_string())?
            } else {
                Vec::new()
            };
            let zoom_scale = args["zoom_scale"].as_f64().unwrap_or(2.0);
            let mut vp = load_video_for_edit(&pdir, id, args)?;
            for s in &mut samples {
                s.x = s.x.clamp(0.0, 1.0);
                s.y = s.y.clamp(0.0, 1.0);
                s.t_ms = s.t_ms.min(vp.duration_ms);
            }
            samples.sort_by_key(|s| s.t_ms);
            for k in &mut keystrokes {
                k.t_ms = k.t_ms.min(vp.duration_ms);
            }
            keystrokes.sort_by_key(|k| k.t_ms);
            let tel_path = media_dir().join(format!("{}-{}.kcap.json", vp.id, new_id("demo")));
            let sidecar = TelemetrySidecar {
                pause_acknowledgements: Vec::new(),
                surface_exposure: Vec::new(),
                version: 1,
                width: vp.width,
                height: vp.height,
                fps: vp.fps,
                duration_ms: vp.duration_ms,
                samples: samples.clone(),
                keystrokes: keystrokes.clone(),
            };
            let json_str = serde_json::to_string_pretty(&sidecar).map_err(|e| e.to_string())?;
            write_file_durable(&tel_path, json_str.as_bytes()).map_err(|e| e.to_string())?;
            let previous_telemetry = vp.telemetry_path.clone();
            vp.telemetry_path = Some(tel_path.to_string_lossy().into_owned());
            vp.zooms = generate_auto_zooms(&samples, vp.duration_ms, zoom_scale);
            if !keystrokes.is_empty() {
                vp.show_keystrokes = true;
            }
            let zoom_count = vp.zooms.len();
            let project_id = vp.id.clone();
            if let Err(err) = save_video_edit(&pdir, vp) {
                let _ = fs::remove_file(&tel_path);
                return Err(err);
            }
            reaper_core::project::remove_replaced_demo_telemetry(
                &project_id,
                previous_telemetry.as_deref(),
                &tel_path,
            );
            Ok(json!({
                "ok": true,
                "telemetry_path": tel_path,
                "zoom_count": zoom_count,
                "keystroke_count": keystrokes.len(),
            }))
        }
        "reaper_export_video" => {
            let id = args["project_id"]
                .as_str()
                .ok_or_else(|| "project_id required".to_string())?;
            let preset_str = args["preset"].as_str().unwrap_or("share");
            let preset = match preset_str {
                "share" => ExportPreset::Share,
                "sharp" => ExportPreset::Sharp,
                "showcase" => ExportPreset::Showcase,
                "gif" => ExportPreset::Gif,
                preset => return Err(format!("unknown export preset: {preset}")),
            };
            let ReaperProject::Video(vp) = load_project(&pdir, id).map_err(|e| e.to_string())?
            else {
                return Err("project is not a video project".into());
            };
            let fps = args["fps"].as_u64().map(|v| v as u32).unwrap_or(vp.fps);
            let max_height = args["max_height"].as_u64().map(|v| v as u32);
            let output_name = args["output_name"].as_str().map(str::to_string);
            let max_size_mb = args
                .get("max_size_mb")
                .map(|value| {
                    value
                        .as_f64()
                        .ok_or_else(|| "max_size_mb must be a number".to_string())
                })
                .transpose()?;
            let expected_revision = args.get("expected_revision").and_then(|v| v.as_u64());
            let async_mode = args["async"].as_bool().unwrap_or(false);
            let payload = json!({
                "project_id": vp.id,
                "expected_revision": expected_revision,
                "options": {
                    "preset": preset_str,
                    "fps": fps,
                    "max_height": max_height,
                    "max_size_mb": max_size_mb,
                    "output_name": output_name,
                }
            });
            let endpoint = if async_mode {
                "/api/export/video/start"
            } else {
                "/api/export/video"
            };
            let timeout = if async_mode {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(600)
            };
            match bridge_request("POST", endpoint, Some(&payload), None, timeout) {
                BridgeCall::Ok(v) => return Ok(v),
                BridgeCall::Err(e) => return Err(e),
                BridgeCall::Unavailable if async_mode => {
                    return Err("reaper-bridge is not running (required for async export)".into());
                }
                BridgeCall::Unavailable => {}
            }
            let res = export_video(
                &vp,
                &ExportOptions {
                    preset,
                    fps,
                    max_height,
                    max_size_mb,
                    output_name,
                    canvas_height: None,
                    video_bitrate: None,
                    watermark: None,
                },
            )?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "reaper_export_status" => {
            match bridge_request(
                "GET",
                "/api/export/status",
                None,
                None,
                Duration::from_secs(5),
            ) {
                BridgeCall::Ok(v) => Ok(v),
                BridgeCall::Err(e) => Err(e),
                BridgeCall::Unavailable => Err("reaper-bridge is not running".into()),
            }
        }
        "reaper_export_cancel" => {
            match bridge_request(
                "POST",
                "/api/export/cancel",
                Some(&json!({})),
                None,
                Duration::from_secs(5),
            ) {
                BridgeCall::Ok(v) => Ok(v),
                BridgeCall::Err(e) => Err(e),
                BridgeCall::Unavailable => Err("reaper-bridge is not running".into()),
            }
        }
        "reaper_inspect_capture" => {
            let target = args["target"].as_str().unwrap_or("");
            inspect_capture(target, &pdir, args["write"].as_bool().unwrap_or(false))
        }
        "reaper_add_note" => {
            let mut body = json!({
                "text": args["text"].as_str().unwrap_or(""),
                "kind": args["kind"].as_str().unwrap_or("note"),
                "source": "agent",
            });
            if let Some(id) = args["project_id"].as_str() {
                body["project_id"] = json!(validate_project_id(id)?);
            }
            if let Some(ts) = args["ts_ms"].as_u64() {
                body["ts_ms"] = json!(ts);
            }
            match bridge_request(
                "POST",
                "/api/notes",
                Some(&body),
                None,
                Duration::from_secs(5),
            ) {
                BridgeCall::Ok(v) => Ok(v),
                BridgeCall::Err(e) => Err(e),
                BridgeCall::Unavailable => Err("reaper-bridge is not running".into()),
            }
        }
        "reaper_list_notes" => {
            let path = match args["project_id"].as_str() {
                Some(id) => format!("/api/notes?project_id={}", validate_project_id(id)?),
                None => "/api/notes".into(),
            };
            match bridge_request("GET", &path, None, None, Duration::from_secs(5)) {
                BridgeCall::Ok(v) => Ok(v),
                BridgeCall::Err(e) => Err(e),
                BridgeCall::Unavailable => Err("reaper-bridge is not running".into()),
            }
        }
        "reaper_record_status" => {
            match bridge_request("GET", "/api/status", None, None, Duration::from_secs(5)) {
                BridgeCall::Ok(v) => Ok(v),
                BridgeCall::Err(e) => Err(e),
                BridgeCall::Unavailable => Err("reaper-bridge is not running".into()),
            }
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

/// Inspects `target`: a `.reapercap`, a picture or video path, or a saved project id.
/// With `write`, a capture that has no manifest yet gets one beside its media.
fn inspect_capture(target: &str, projects: &Path, write: bool) -> Result<Value, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("target (a capture path or project id) is required".into());
    }
    let path = Path::new(target);
    let summary = if path.exists() {
        bundle::inspect(path).map_err(|e| e.to_string())?
    } else {
        let id = validate_project_id(target).map_err(|_| format!("no capture at {target}"))?;
        let project = load_project(projects, &id)
            .map_err(|_| format!("no capture file or saved project named {target}"))?;
        bundle::inspect_project(&project, projects).map_err(|e| e.to_string())?
    };
    let mut value = serde_json::to_value(&summary).map_err(|e| e.to_string())?;
    if write && summary.manifest_path.is_none() {
        let dest = bundle::manifest_path_for(Path::new(&summary.media_path))
            .ok_or("the media has no file name")?;
        bundle::write_manifest(&dest, &summary.manifest).map_err(|e| e.to_string())?;
        value["manifest_path"] = json!(dest.display().to_string());
    }
    Ok(value)
}

/// `reaper-mcp inspect <path|project-id> [--write]`: prints the capture summary as JSON.
fn run_inspect_cli(args: &[String]) -> i32 {
    let write = args.iter().any(|a| a == "--write");
    let targets: Vec<&String> = args.iter().filter(|a| *a != "--write").collect();
    let [target] = targets.as_slice() else {
        eprintln!("Usage: reaper inspect <capture.reapercap|picture|video|project-id> [--write]");
        return 2;
    };
    match inspect_capture(target, &projects_dir(), write) {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
            0
        }
        Err(error) => {
            eprintln!("reaper: {error}");
            1
        }
    }
}

/// Protocol revisions this server speaks, newest first.
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The client's requested revision when this server speaks it, else the newest one.
fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| SUPPORTED_PROTOCOL_VERSIONS.iter().find(|v| **v == r))
        .copied()
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0])
}

const INSTRUCTIONS: &str = "Reaper is a local screen capture and video studio. \
Start read-only: the `reaper://projects` resource or `reaper_list_projects` lists saved \
projects, and `reaper_inspect_capture` reads one capture (manifest, OCR text, notes, \
chapters, captions) without changing it. Frames and contact sheets are OCR-scanned for \
secrets locally before their path is returned; a path that fails the scan (or whose scan \
cannot run) comes back null, so never pass `allow_unsafe: true` for an image bound for a \
cloud vision model. Edits are compare-and-swap: read the project's `revision`, pass it as \
`expected_revision`, and on a stale-revision error re-read and retry. Long exports run \
with `async: true` and are polled with `reaper_export_status`.";

fn initialize_result(params: &Value) -> Value {
    json!({
        "protocolVersion": negotiate_protocol_version(params["protocolVersion"].as_str()),
        "capabilities": {
            "tools": { "listChanged": false },
            "resources": { "subscribe": false, "listChanged": false },
            "prompts": { "listChanged": false }
        },
        "serverInfo": {
            "name": "reaper-mcp",
            "title": "Reaper capture & video studio",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": INSTRUCTIONS,
    })
}

/// A tool's result as MCP `structuredContent`, which must be a JSON object: a project list
/// becomes `{count, projects}`, any other array `{count, items}` and a scalar `{value}`.
fn structured_result(name: &str, value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        Value::Array(items) => {
            let key = if name == "reaper_list_projects" {
                "projects"
            } else {
                "items"
            };
            json!({ "count": items.len(), key: items })
        }
        other => json!({ "value": other }),
    }
}

fn is_known_tool(name: &str) -> bool {
    tool_definitions()
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["name"] == name))
}

fn tools_call(params: &Value) -> Result<Value, RpcError> {
    let name = params["name"]
        .as_str()
        .ok_or((INVALID_PARAMS, "tools/call needs a tool `name`".to_string()))?;
    if !is_known_tool(name) {
        return Err((INVALID_PARAMS, format!("Unknown tool: {name}")));
    }
    let args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(args @ Value::Object(_)) => args.clone(),
        Some(_) => {
            return Err((
                INVALID_PARAMS,
                "tool `arguments` must be a JSON object".to_string(),
            ))
        }
    };
    Ok(tool_result(name, call_tool(name, &args)))
}

/// A `tools/call` result: a success carries `structuredContent` (always an object) and the
/// same JSON as text; a runtime failure is `isError` with its message.
fn tool_result(name: &str, outcome: Result<Value, String>) -> Value {
    match outcome {
        Ok(value) => {
            let structured = structured_result(name, value);
            json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&structured).unwrap_or_default(),
                }],
                "structuredContent": structured,
                "isError": false,
            })
        }
        Err(msg) => json!({
            "isError": true,
            "content": [{ "type": "text", "text": msg }]
        }),
    }
}

fn dispatch(method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => Ok(initialize_result(params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => tools_call(params),
        "resources/list" => Ok(json!({ "resources": resource_definitions() })),
        "resources/templates/list" => {
            Ok(json!({ "resourceTemplates": resource_template_definitions() }))
        }
        "resources/read" => {
            let uri = params["uri"].as_str().ok_or((
                INVALID_PARAMS,
                "resources/read needs a string `uri`".to_string(),
            ))?;
            read_resource(uri)
        }
        "prompts/list" => Ok(json!({ "prompts": prompt_definitions() })),
        "prompts/get" => {
            let name = params["name"].as_str().ok_or((
                INVALID_PARAMS,
                "prompts/get needs a prompt `name`".to_string(),
            ))?;
            get_prompt(name, &params["arguments"]).map_err(|msg| (INVALID_PARAMS, msg))
        }
        _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
    }
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } })
}

/// Answers one request. A notification (no `id`) is accepted and answered with nothing.
fn handle_rpc(req: &RpcRequest) -> Option<Value> {
    let id = req.id.clone()?;
    let params = if req.params.is_null() {
        json!({})
    } else {
        req.params.clone()
    };
    Some(match dispatch(&req.method, &params) {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, msg)) => rpc_error(id, code, msg),
    })
}

/// Validates one JSON-RPC 2.0 message and answers it. Notifications and stray responses
/// (a `result` or `error` with no `method`) get no reply; anything malformed gets `-32600`.
fn handle_message(msg: &Value) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(rpc_error(
            Value::Null,
            INVALID_REQUEST,
            "Invalid request: not an object",
        ));
    };
    if !obj.contains_key("method") && (obj.contains_key("result") || obj.contains_key("error")) {
        return None;
    }
    let id = match obj.get("id") {
        None => None,
        Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => Some(id.clone()),
        Some(_) => {
            return Some(rpc_error(
                Value::Null,
                INVALID_REQUEST,
                "Invalid request: `id` must be a string, number or null",
            ))
        }
    };
    let reply_id = id.clone().unwrap_or(Value::Null);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(rpc_error(
            reply_id,
            INVALID_REQUEST,
            "Invalid request: `jsonrpc` must be \"2.0\"",
        ));
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(rpc_error(
            reply_id,
            INVALID_REQUEST,
            "Invalid request: `method` must be a string",
        ));
    };
    let params = match obj.get("params") {
        None => Value::Null,
        Some(p @ (Value::Object(_) | Value::Array(_))) => p.clone(),
        Some(_) => {
            return Some(rpc_error(
                reply_id,
                INVALID_REQUEST,
                "Invalid request: `params` must be an object or array",
            ))
        }
    };
    handle_rpc(&RpcRequest {
        jsonrpc: "2.0".into(),
        id,
        method: method.to_string(),
        params,
    })
}

/// Answers one line: a message or a batch. An empty batch is invalid; a batch of only
/// notifications gets no reply.
fn handle_rpc_line(trimmed: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Array(batch)) if batch.is_empty() => Some(rpc_error(
            Value::Null,
            INVALID_REQUEST,
            "Invalid request: empty batch",
        )),
        Ok(Value::Array(batch)) => {
            let replies: Vec<Value> = batch.iter().filter_map(handle_message).collect();
            (!replies.is_empty()).then_some(Value::Array(replies))
        }
        Ok(msg) => handle_message(&msg),
        Err(e) => Some(rpc_error(
            Value::Null,
            PARSE_ERROR,
            format!("Parse error: {e}"),
        )),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "inspect") {
        std::process::exit(run_inspect_cli(&args[1..]));
    }
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_rpc_line(trimmed) {
            if let Ok(encoded) = serde_json::to_string(&resp) {
                let _ = writeln!(stdout, "{encoded}");
                let _ = stdout.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_api_keys_jwts_and_private_keys_locally() {
        let sample = "OPENAI_API_KEY=sk-proj-1234567890abcdef1234\n\
                      GITHUB_TOKEN=ghp_1234567890abcdefghij\n\
                      GITLAB=glpat-1234567890abcdefghij\n\
                      HF=hf_1234567890abcdefghijkl\n\
                      -----BEGIN OPENSSH PRIVATE KEY-----\n\
                      normal text hello world";
        let findings = scan_text_for_secrets(sample);
        assert_eq!(findings.len(), 5);
        assert_eq!(findings[0].kind, "openai_or_stripe_key");
        assert!(!findings[0].preview.contains("proj"));
        assert_eq!(findings[1].kind, "github_pat");
        assert_eq!(findings[2].kind, "gitlab_pat");
        assert_eq!(findings[3].kind, "huggingface_token");
        assert_eq!(findings[4].kind, "private_key_pem");
    }

    #[test]
    fn unsafe_image_path_is_withheld_unless_allowed() {
        let path = Path::new("/tmp/frame.png");
        assert_eq!(released_path(path, true, false), json!("/tmp/frame.png"));
        assert_eq!(released_path(path, false, false), Value::Null);
        assert_eq!(released_path(path, false, true), json!("/tmp/frame.png"));
    }

    #[test]
    fn ocr_failure_fails_closed_for_cloud_vision() {
        let (findings, err, safe) =
            scan_image_fail_closed("reaper-nonexistent-tesseract-bin", Path::new("/tmp/x.png"));
        assert!(findings.is_empty());
        assert!(err.is_some());
        assert!(!safe, "OCR failure must fail closed");
    }

    #[test]
    fn malformed_json_returns_parse_error_32700() {
        let resp = handle_rpc_line("{not valid json").unwrap();
        assert_eq!(resp["error"]["code"], -32700);
        assert!(resp["id"].is_null());
    }

    #[test]
    fn merge_cuts_preserves_existing_and_coalesces_overlaps() {
        let merged = merge_cuts(&[[1000, 2000], [5000, 6000]], &[[1500, 2500], [3000, 3500]]);
        assert_eq!(merged, vec![[1000, 2500], [3000, 3500], [5000, 6000]]);
    }

    #[test]
    fn mcp_initialize_and_tools_list_return_valid_jsonrpc() {
        let init = handle_rpc(&RpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "initialize".into(),
            params: json!({}),
        })
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "reaper-mcp");

        let list = handle_rpc(&RpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(2)),
            method: "tools/list".into(),
            params: json!({}),
        })
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 17);
        let export = tools
            .iter()
            .find(|tool| tool["name"] == "reaper_export_video")
            .unwrap();
        assert_eq!(
            export["inputSchema"]["properties"]["max_size_mb"]["type"],
            "number"
        );

        let resources = handle_rpc(&RpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(3)),
            method: "resources/list".into(),
            params: json!({}),
        })
        .unwrap();
        assert!(!resources["result"]["resources"]
            .as_array()
            .unwrap()
            .is_empty());

        let prompts = handle_rpc(&RpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(4)),
            method: "prompts/list".into(),
            params: json!({}),
        })
        .unwrap();
        assert_eq!(prompts["result"]["prompts"].as_array().unwrap().len(), 2);
    }

    fn rpc(line: Value) -> Value {
        handle_rpc_line(&line.to_string()).expect("a reply")
    }

    #[test]
    fn initialize_negotiates_the_protocol_and_describes_the_server() {
        for v in SUPPORTED_PROTOCOL_VERSIONS {
            let r = rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": v, "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}));
            assert_eq!(r["result"]["protocolVersion"], v);
        }
        let r = rpc(json!({"jsonrpc": "2.0", "id": "a", "method": "initialize",
            "params": {"protocolVersion": "1999-01-01"}}));
        let result = &r["result"];
        assert_eq!(r["id"], "a");
        assert_eq!(result["protocolVersion"], "2025-11-25");
        assert_eq!(
            result["serverInfo"]["title"],
            "Reaper capture & video studio"
        );
        assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(result["capabilities"]["resources"]["subscribe"], false);
        assert_eq!(result["capabilities"]["resources"]["listChanged"], false);
        assert_eq!(result["capabilities"]["prompts"]["listChanged"], false);
        let instructions = result["instructions"].as_str().unwrap();
        for needle in [
            "reaper_inspect_capture",
            "reaper://projects",
            "expected_revision",
            "secret",
        ] {
            assert!(
                instructions.contains(needle),
                "instructions mention {needle}"
            );
        }
        let bare = rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "initialize"}));
        assert_eq!(bare["result"]["protocolVersion"], "2025-11-25");
    }

    #[test]
    fn notifications_and_stray_responses_get_no_reply() {
        for line in [
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 3, "reason": "x"}}),
            json!({"jsonrpc": "2.0", "method": "tools/call", "params": {"name": "reaper_export_cancel"}}),
            json!({"jsonrpc": "2.0", "id": 9, "result": {}}),
            json!({"jsonrpc": "2.0", "id": 9, "error": {"code": -1, "message": "x"}}),
        ] {
            assert_eq!(handle_rpc_line(&line.to_string()), None, "{line}");
        }
    }

    #[test]
    fn batches_answer_each_request_and_skip_notifications() {
        let r = rpc(json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping"},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            {"jsonrpc": "2.0", "id": 2, "method": "nope"},
            7
        ]));
        let replies = r.as_array().unwrap();
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["id"], 1);
        assert_eq!(replies[0]["result"], json!({}));
        assert_eq!(replies[1]["error"]["code"], -32601);
        assert_eq!(replies[2]["error"]["code"], -32600);
        let empty = rpc(json!([]));
        assert_eq!(empty["error"]["code"], -32600);
        assert!(empty["id"].is_null());
        let quiet = json!([{"jsonrpc": "2.0", "method": "notifications/initialized"}]);
        assert_eq!(handle_rpc_line(&quiet.to_string()), None);
    }

    #[test]
    fn malformed_requests_are_invalid_requests() {
        let cases = [
            (json!({"id": 1, "method": "ping"}), json!(1)),
            (
                json!({"jsonrpc": "1.0", "id": 1, "method": "ping"}),
                json!(1),
            ),
            (
                json!({"jsonrpc": "2.0", "id": {"x": 1}, "method": "ping"}),
                Value::Null,
            ),
            (
                json!({"jsonrpc": "2.0", "id": [1], "method": "ping"}),
                Value::Null,
            ),
            (json!({"jsonrpc": "2.0", "id": 1, "method": 5}), json!(1)),
            (json!({"jsonrpc": "2.0", "id": 1}), json!(1)),
            (
                json!({"jsonrpc": "2.0", "id": 1, "method": "ping", "params": "x"}),
                json!(1),
            ),
            (json!("ping"), Value::Null),
        ];
        for (msg, id) in cases {
            let r = rpc(msg.clone());
            assert_eq!(r["jsonrpc"], "2.0");
            assert_eq!(r["error"]["code"], -32600, "{msg}");
            assert_eq!(r["id"], id, "{msg}");
        }
        let null_id = rpc(json!({"jsonrpc": "2.0", "id": null, "method": "ping"}));
        assert!(null_id["id"].is_null());
        assert_eq!(null_id["result"], json!({}));
    }

    #[test]
    fn bad_params_are_protocol_errors_not_tool_errors() {
        let call = |params: Value| {
            rpc(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
        };
        assert_eq!(call(json!({}))["error"]["code"], -32602);
        assert_eq!(call(json!({"name": 3}))["error"]["code"], -32602);
        let unknown = call(json!({"name": "reaper_delete_everything"}));
        assert_eq!(unknown["error"]["code"], -32602);
        assert!(
            unknown.get("result").is_none(),
            "an unknown tool is not isError"
        );
        let bad_args = call(json!({"name": "reaper_get_project", "arguments": [1]}));
        assert_eq!(bad_args["error"]["code"], -32602);
        let bad_args = call(json!({"name": "reaper_get_project", "arguments": "x"}));
        assert_eq!(bad_args["error"]["code"], -32602);

        let read = |params: Value| {
            rpc(json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read", "params": params}))
        };
        assert_eq!(read(json!({}))["error"]["code"], -32602);
        assert_eq!(read(json!({"uri": 4}))["error"]["code"], -32602);
        assert_eq!(
            read(json!({"uri": "reaper://nope"}))["error"]["code"],
            -32002
        );
        assert_eq!(
            read(json!({"uri": "file:///etc/passwd"}))["error"]["code"],
            -32002
        );

        let prompt = |params: Value| {
            rpc(json!({"jsonrpc": "2.0", "id": 3, "method": "prompts/get", "params": params}))
        };
        assert_eq!(prompt(json!({}))["error"]["code"], -32602);
        assert_eq!(prompt(json!({"name": "nope"}))["error"]["code"], -32602);
        let ok = prompt(json!({"name": "polish-product-demo", "arguments": {"project_id": "p1"}}));
        assert!(ok["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("p1"));
    }

    #[test]
    fn a_missing_project_resource_is_resource_not_found() {
        let dir = std::env::temp_dir().join(format!(
            "reaper-mcp-res-{}-{}",
            std::process::id(),
            new_id("t")
        ));
        fs::create_dir_all(&dir).unwrap();
        let uri = "reaper://projects/missing/brief";
        let (code, msg) = load_resource_video(&dir, "missing", uri).unwrap_err();
        assert_eq!(code, -32002);
        assert!(msg.contains(uri));
        let (code, _) = load_resource_video(&dir, "../escape", uri).unwrap_err();
        assert_eq!(code, -32002);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_tool_has_a_title_annotations_and_described_properties() {
        let tools = tool_definitions();
        let tools = tools.as_array().unwrap();
        assert_eq!(tools.len(), 17);
        let read_only = [
            "reaper_list_projects",
            "reaper_get_project",
            "reaper_scan_secrets",
            "reaper_export_status",
            "reaper_record_status",
            "reaper_list_notes",
        ];
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            assert!(
                !tool["title"].as_str().unwrap_or("").is_empty(),
                "{name} title"
            );
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            let a = &tool["annotations"];
            for hint in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(a[hint].is_boolean(), "{name} {hint}");
            }
            assert_eq!(a["openWorldHint"], false, "{name}");
            let ro = read_only.contains(&name);
            assert_eq!(a["readOnlyHint"], ro, "{name}");
            if ro {
                assert_eq!(a["destructiveHint"], false, "{name}");
                assert_eq!(a["idempotentHint"], true, "{name}");
            }
            for (prop, schema) in tool["inputSchema"]["properties"].as_object().unwrap() {
                assert!(
                    schema["description"].is_string(),
                    "{name}.{prop} description"
                );
            }
        }
        let inspect = tools
            .iter()
            .find(|t| t["name"] == "reaper_inspect_capture")
            .unwrap();
        assert_eq!(
            inspect["annotations"],
            json!({"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false})
        );
    }

    #[test]
    fn structured_content_is_always_an_object() {
        let list = tool_result(
            "reaper_list_projects",
            Ok(json!([{"id": "a"}, {"id": "b"}])),
        );
        assert_eq!(list["isError"], false);
        assert_eq!(
            list["structuredContent"],
            json!({"count": 2, "projects": [{"id": "a"}, {"id": "b"}]})
        );
        let text: Value =
            serde_json::from_str(list["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, list["structuredContent"]);

        let obj = tool_result("reaper_get_project", Ok(json!({"id": "a", "revision": 3})));
        assert_eq!(obj["structuredContent"], json!({"id": "a", "revision": 3}));
        assert_eq!(obj["content"][0]["type"], "text");

        let notes = tool_result("reaper_list_notes", Ok(json!([1, 2, 3])));
        assert_eq!(
            notes["structuredContent"],
            json!({"count": 3, "items": [1, 2, 3]})
        );
        let scalar = tool_result("reaper_export_cancel", Ok(json!(true)));
        assert_eq!(scalar["structuredContent"], json!({"value": true}));
        for r in [&list, &obj, &notes, &scalar] {
            assert!(r["structuredContent"].is_object());
        }

        let err = tool_result("reaper_get_project", Err("project_id required".into()));
        assert_eq!(err["isError"], true);
        assert_eq!(err["content"][0]["text"], "project_id required");
        assert!(err.get("structuredContent").is_none());
    }

    #[test]
    fn inspect_reads_a_capture_and_keeps_its_manifest() {
        let dir = std::env::temp_dir().join(format!(
            "reaper-mcp-inspect-{}-{}",
            std::process::id(),
            new_id("t")
        ));
        fs::create_dir_all(&dir).unwrap();
        let shot = dir.join("shot.png");
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(640u32.to_be_bytes());
        png.extend(480u32.to_be_bytes());
        fs::write(&shot, &png).unwrap();
        let shown = inspect_capture(&shot.to_string_lossy(), &dir, true).unwrap();
        assert_eq!(shown["manifest"]["kind"], "screenshot");
        assert_eq!(shown["manifest"]["dims"]["width"], 640);
        let manifest = dir.join("shot.png.reapercap");
        assert_eq!(shown["manifest_path"], manifest.to_string_lossy().as_ref());
        let again = inspect_capture(&manifest.to_string_lossy(), &dir, false).unwrap();
        assert_eq!(again["manifest"], shown["manifest"]);
        assert!(inspect_capture("../nope", &dir, false).is_err());
        assert!(inspect_capture("", &dir, false).is_err());
        assert!(inspect_capture("rec-missing", &dir, false).is_err());
        let tools = tool_definitions();
        for name in [
            "reaper_inspect_capture",
            "reaper_add_note",
            "reaper_list_notes",
        ] {
            assert!(
                tools.as_array().unwrap().iter().any(|t| t["name"] == name),
                "{name}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }
}
