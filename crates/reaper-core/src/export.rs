use crate::format::{self, LayoutInput, Rect};
use crate::project::{
    export_captions_srt, exports_dir, BackdropConfig, CaptionStyle, MonitorTrack, VideoProject,
};
use crate::render_plan::{fallback_gaps, telemetry_of, FallbackGap, RenderPlan};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use uuid::Uuid;

const CAPTION_FONT: &[u8] = include_bytes!("../../../assets/fonts/Geist.ttf");
/// libass sizes a font by its Windows ascent plus descent, the GPU export by its em; Geist's
/// is 1.35 em, so the same `FontSize` is that much larger in ASS.
const GEIST_WIN_HEIGHT_PER_EM: f64 = 1.35;

pub const EXPORT_CANCELLED: &str = "Export cancelled";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExportPreset {
    Share,
    Sharp,
    Showcase,
    Gif,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportOptions {
    pub preset: ExportPreset,
    #[serde(default = "default_fps")]
    pub fps: u32,
    #[serde(default)]
    pub max_height: Option<u32>,
    #[serde(default)]
    pub max_size_mb: Option<f64>,
    #[serde(default)]
    pub output_name: Option<String>,
    /// Canvas height for fixed aspects (1440 and 2160 for long-form YouTube).
    #[serde(default)]
    pub canvas_height: Option<u32>,
    /// Target video bitrate in bits per second when no size limit applies.
    #[serde(default)]
    pub video_bitrate: Option<u32>,
    /// Overrides the project's "Shot on REAPER" choice for this export.
    #[serde(default)]
    pub watermark: Option<bool>,
}

impl ExportOptions {
    /// The project as the renderers see it for this export: the mark resolved.
    pub fn resolve(&self, project: &VideoProject) -> VideoProject {
        let mut resolved = project.clone();
        resolved.watermark = Some(self.watermark.or(project.watermark).unwrap_or(true));
        resolved
    }

    fn layout(&self, project: &VideoProject) -> format::Layout {
        let input = LayoutInput::of(project);
        let out_height = format::export_out_height(&input, self.canvas_height, self.max_height);
        format::export_layout(&input, out_height)
    }
}

fn default_fps() -> u32 {
    60
}

fn export_size_limit_bytes(max_size_mb: f64) -> Result<f64, String> {
    let limit_bytes = max_size_mb * 1_000_000.0;
    if !limit_bytes.is_finite() || limit_bytes <= 0.0 {
        return Err("maximum export size must be a positive, finite number of MB".into());
    }
    Ok(limit_bytes)
}

pub fn video_bitrate_budget(
    max_size_mb: f64,
    duration_s: f64,
    audio_bps: u32,
) -> Result<u32, String> {
    let limit_bytes = export_size_limit_bytes(max_size_mb)?;
    if !duration_s.is_finite() || duration_s <= 0.0 {
        return Err("cannot calculate a bitrate for an empty or invalid export duration".into());
    }
    let budget = ((limit_bytes * 8.0 / duration_s) - f64::from(audio_bps)) * 0.90;
    Ok(budget.clamp(350_000.0, 100_000_000.0) as u32)
}

pub fn video_bitrate_args(bps: u32) -> [String; 6] {
    [
        "-b:v".into(),
        bps.to_string(),
        "-maxrate".into(),
        bps.to_string(),
        "-bufsize".into(),
        bps.saturating_mul(2).to_string(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportResult {
    pub output_path: String,
    pub size_bytes: u64,
    pub preset: ExportPreset,
    /// Rendered by the ffmpeg fallback instead of the GPU.
    #[serde(default)]
    pub fallback: bool,
}

/// `reaper-render`'s exit status when it found no usable GPU: the fallback may take over.
pub const GPU_UNAVAILABLE_EXIT: i32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum ExportFailure {
    Failed(String),
    /// The export would run on the fallback, which leaves these effects out. Nothing was
    /// rendered; export again with consent to go ahead without them.
    NeedsConsent {
        gpu_error: Option<String>,
        gaps: Vec<FallbackGap>,
    },
}

impl ExportFailure {
    pub fn message(&self) -> String {
        match self {
            Self::Failed(message) => message.clone(),
            Self::NeedsConsent { gaps, .. } => {
                let names: Vec<&str> = gaps.iter().map(|g| g.label).collect();
                format!(
                    "Exporting without the GPU would leave out: {}",
                    names.join(", ")
                )
            }
        }
    }
}

impl From<String> for ExportFailure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for ExportFailure {
    fn from(message: &str) -> Self {
        Self::Failed(message.into())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExportProgress {
    pub frame: u64,
    pub total_frames: u64,
    pub percent: f64,
    pub elapsed_ms: u64,
    pub eta_ms: Option<u64>,
    pub stage: String,
    pub bytes: u64,
}

pub struct ExportAssets {
    pub dir: PathBuf,
    pub backdrop_ppm: PathBuf,
    pub frame_mask_pgm: PathBuf,
    pub webcam_mask_pgm: Option<PathBuf>,
    pub out_w: u32,
    pub out_h: u32,
    pub frame_x: u32,
    pub frame_y: u32,
    pub frame_w: u32,
    pub frame_h: u32,
    pub pad: u32,
    pub webcam_rect: Rect,
    pub captions_srt: Option<PathBuf>,
    /// The bundled Geist the GPU export draws captions with, for libass.
    pub caption_fonts: Option<PathBuf>,
    /// Short-form safe area captions stay inside, when the format has one.
    pub safe: Option<Rect>,
    /// Per-frame `crop@view` commands: the part of the recording each frame shows after
    /// reframing and zoom, from the shared [`RenderPlan`]. None when every frame shows
    /// the whole recording.
    pub view_commands: Option<PathBuf>,
    /// The browser bar above the frame, drawn once: the image and its height.
    pub bar: Option<(PathBuf, u32)>,
    pub watermark: Option<(PathBuf, Rect)>,
    pub plan: RenderPlan,
}

impl Drop for ExportAssets {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn parse_hex_rgb(hex: &str, fallback: [u8; 3]) -> [u8; 3] {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 {
        return fallback;
    }
    let Ok(r) = u8::from_str_radix(&s[0..2], 16) else {
        return fallback;
    };
    let Ok(g) = u8::from_str_radix(&s[2..4], 16) else {
        return fallback;
    };
    let Ok(b) = u8::from_str_radix(&s[4..6], 16) else {
        return fallback;
    };
    [r, g, b]
}

fn lerp_rgb(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        (a[0] as f64 + (b[0] as f64 - a[0] as f64) * u).round() as u8,
        (a[1] as f64 + (b[1] as f64 - a[1] as f64) * u).round() as u8,
        (a[2] as f64 + (b[2] as f64 - a[2] as f64) * u).round() as u8,
    ]
}

fn sdf_rounded_box(px: f64, py: f64, bx: f64, by: f64, r: f64) -> f64 {
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

#[allow(clippy::too_many_arguments)]
fn write_backdrop_ppm(
    path: &Path,
    out_w: u32,
    out_h: u32,
    frame: Rect,
    pixel_scale: f64,
    radius: f64,
    shadow: f64,
    bg: &BackdropConfig,
    base: Option<&[u8]>,
) -> Result<(), String> {
    let (frame_w, frame_h) = (frame.w, frame.h);
    let ca = parse_hex_rgb(&bg.color_a, [15, 23, 42]);
    let cb = parse_hex_rgb(&bg.color_b, [29, 78, 216]);
    let cc = parse_hex_rgb(&bg.color_c, [124, 58, 237]);
    let rad = (bg.angle - 90.0).to_radians();
    let dx = rad.cos();
    let dy = rad.sin();

    let header = format!("P6\n{out_w} {out_h}\n255\n");
    let mut buf = Vec::with_capacity(header.len() + (out_w * out_h * 3) as usize);
    buf.extend_from_slice(header.as_bytes());

    let cx = frame.x + frame_w * 0.5;
    let cy = frame.y + frame_h * 0.5 + shadow * 18.0 * pixel_scale;
    let half_w = frame_w * 0.5;
    let half_h = frame_h * 0.5;
    let blur = (shadow * 42.0 * pixel_scale).max(1.0);
    let inset = frame.x > 0.0 || frame.y > 0.0;
    let max_alpha = (shadow * 0.62).clamp(0.0, 0.85);
    let r = radius.clamp(0.0, half_w.min(half_h));

    for y in 0..out_h {
        let ny = (y as f64 / out_h.max(1) as f64) - 0.5;
        for x in 0..out_w {
            let nx = (x as f64 / out_w.max(1) as f64) - 0.5;
            let base_px = base.and_then(|b| {
                let i = (y as usize * out_w as usize + x as usize) * 3;
                b.get(i..i + 3).map(|px| [px[0], px[1], px[2]])
            });
            let mut rgb = if let Some(px) = base_px {
                px
            } else if bg.kind == "solid" {
                ca
            } else {
                let t = ((nx * dx + ny * dy) + 0.5).clamp(0.0, 1.0);
                if t < 0.52 {
                    lerp_rgb(ca, cb, t / 0.52)
                } else {
                    lerp_rgb(cb, cc, (t - 0.52) / 0.48)
                }
            };
            if max_alpha > 0.01 && inset {
                let d = sdf_rounded_box(x as f64 - cx, y as f64 - cy, half_w, half_h, r);
                if d < blur * 2.2 {
                    let s_alpha = if d <= 0.0 {
                        max_alpha
                    } else {
                        max_alpha * (-((d / blur).powi(2)) * 1.4).exp()
                    };
                    let inv = 1.0 - s_alpha;
                    rgb = [
                        (rgb[0] as f64 * inv) as u8,
                        (rgb[1] as f64 * inv) as u8,
                        (rgb[2] as f64 * inv) as u8,
                    ];
                }
            }
            buf.extend_from_slice(&rgb);
        }
    }
    fs::write(path, buf).map_err(|e| format!("failed to write backdrop: {e}"))
}

fn write_rounded_mask_pgm(
    path: &Path,
    w: u32,
    h: u32,
    radius: f64,
    shape: &str,
) -> Result<(), String> {
    let header = format!("P5\n{w} {h}\n255\n");
    let mut buf = Vec::with_capacity(header.len() + (w * h) as usize);
    buf.extend_from_slice(header.as_bytes());
    let hw = w as f64 * 0.5;
    let hh = h as f64 * 0.5;
    let r = match shape {
        "circle" => hw.min(hh),
        "squircle" => hw.min(hh) * 0.56,
        _ => radius.clamp(0.0, hw.min(hh)),
    };
    for y in 0..h {
        let py = y as f64 + 0.5 - hh;
        for x in 0..w {
            let px = x as f64 + 0.5 - hw;
            let d = sdf_rounded_box(px, py, hw, hh, r);
            let alpha = (0.5 - d).clamp(0.0, 1.0);
            buf.push((alpha * 255.0).round() as u8);
        }
    }
    fs::write(path, buf).map_err(|e| format!("failed to write alpha mask: {e}"))
}

fn read_ppm_rgb(path: &Path, w: u32, h: u32) -> Option<Vec<u8>> {
    let data = fs::read(path).ok()?;
    let header = format!("P6\n{w} {h}\n255\n");
    let body = data.strip_prefix(header.as_bytes())?;
    (body.len() == w as usize * h as usize * 3).then(|| body.to_vec())
}

pub fn ffmpeg_filter_value(raw: &str) -> String {
    let mut option_level = String::with_capacity(raw.len() + 8);
    for c in raw.chars() {
        if matches!(c, '\\' | '\'' | ':') {
            option_level.push('\\');
        }
        option_level.push(c);
    }
    let mut graph_level = String::with_capacity(option_level.len() + 8);
    for c in option_level.chars() {
        if matches!(c, '\\' | '\'' | '[' | ']' | ',' | ';') {
            graph_level.push('\\');
        }
        graph_level.push(c);
    }
    graph_level
}

fn ffmpeg_has_filter(name: &str) -> bool {
    static FILTERS: OnceLock<String> = OnceLock::new();
    FILTERS
        .get_or_init(|| {
            crate::capture::pdeathsig_command("ffmpeg")
                .args(["-hide_banner", "-filters"])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        })
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// Where burned captions sit in the fallback export, in output pixels: the same rules as
/// the preview and the GPU export (frame-relative position, kept inside the short-form safe
/// area, lifted clear of the mark).
pub struct CaptionPlacement {
    pub out_w: u32,
    pub out_h: u32,
    pub frame: Rect,
    pub safe: Option<Rect>,
    pub mark: Option<Rect>,
}

pub fn subtitle_force_style(style: &CaptionStyle, at: &CaptionPlacement) -> String {
    const PLAY_RES_X: f64 = 384.0;
    const PLAY_RES_Y: f64 = 288.0;
    let out_w = f64::from(at.out_w.max(1));
    let out_h = f64::from(at.out_h.max(1));
    let frame = at.frame;
    let unit = frame.h / 1080.0;
    let to_play_x = |px: f64| (px / out_w * PLAY_RES_X).round().max(0.0);
    let to_play = |px: f64| (px / out_h * PLAY_RES_Y).round().max(0.0);
    let scale = style.font_scale.clamp(0.75, 1.5);
    let canvas_unit = (out_w.min(out_h) / 1080.0).max(unit);
    let font_px = (30.0 * canvas_unit * scale).round().max(12.0);
    let font = (font_px * GEIST_WIN_HEIGHT_PER_EM / out_h * PLAY_RES_Y * 10.0).round() / 10.0;
    let font = font.max(6.0);
    let pad_y = if style.preset == "minimal" {
        0.42
    } else {
        0.56
    };
    let box_h = (font_px * (1.28 + pad_y * 2.0)).ceil();
    let max_w = (frame.w * 0.88)
        .min(at.safe.map_or(out_w, |s| s.w))
        .max(64.0);
    let span = Rect {
        x: frame.x + (frame.w - max_w) * 0.5,
        y: 0.0,
        w: max_w,
        h: 0.0,
    };
    let span = match at.safe {
        Some(safe) => Rect {
            x: span.x.max(safe.x).min((safe.right() - span.w).max(safe.x)),
            ..span
        },
        None => span,
    };
    let mut y = match style.position.as_str() {
        "top" => frame.y + 36.0 * unit,
        "center" => frame.y + (frame.h - box_h) * 0.5,
        _ => frame.bottom() - box_h - 40.0 * unit,
    };
    if let Some(safe) = at.safe {
        y = y
            .min(safe.bottom() - box_h - 12.0 * unit)
            .max(safe.y + 12.0 * unit);
    }
    let y = format::lift_clear_of(
        Rect {
            y,
            h: box_h,
            ..span
        },
        at.mark,
        12.0 * unit,
    )
    .y;
    let text_inset = ((box_h - font_px * GEIST_WIN_HEIGHT_PER_EM) * 0.5).max(0.0);
    let (alignment, margin_v) = if style.position == "top" {
        (8, to_play(y + text_inset))
    } else {
        (2, to_play(out_h - y - box_h + text_inset))
    };
    let margin_l = to_play_x(span.x);
    let margin_r = to_play_x(out_w - span.right());
    let look = if style.preset == "outline" {
        "BorderStyle=1,Outline=1.5,Shadow=0".to_string()
    } else if style.preset == "bold" {
        "BorderStyle=1,Outline=2.2,Shadow=0".to_string()
    } else {
        let alpha = if style.preset == "minimal" {
            "52"
        } else {
            "24"
        };
        let pad = (text_inset / out_h * PLAY_RES_Y * 10.0).round() / 10.0;
        format!("BorderStyle=3,Outline={pad},Shadow=0,BackColour=&H{alpha}0F0B0A")
    };
    format!(
        "FontName=Geist,Bold=1,FontSize={font},Alignment={alignment},MarginV={margin_v},MarginL={margin_l},MarginR={margin_r},{look}"
    )
}

/// Output-time windows `(start, cut, end)` in seconds around each cut where a fade dips
/// to black or a dissolve shows the backdrop, the same half-windows as
/// [`reaper_scene::evaluate_transition`] (eased there, linear here).
pub fn cut_transition_windows(
    edl: &reaper_audio::EditDecisionList,
    transition: &str,
) -> Vec<(f64, f64, f64)> {
    let half: f64 = match transition {
        "fade" => 160.0,
        "dissolve" => 200.0,
        _ => return Vec::new(),
    };
    edl.segments_ms
        .windows(2)
        .take(16)
        .filter_map(|pair| {
            let (left, right) = (pair[0], pair[1]);
            let w_left = half.min(left.1.saturating_sub(left.0) as f64 * 0.35);
            let w_right = half.min(right.1.saturating_sub(right.0) as f64 * 0.35);
            let cut = edl.source_to_output_ms(left.1 as f64);
            let a = edl.source_to_output_ms(left.1 as f64 - w_left.max(0.0));
            let b = edl.source_to_output_ms(right.0 as f64 + w_right.max(0.0));
            (b > a + 1.0).then_some((a / 1000.0, cut / 1000.0, b / 1000.0))
        })
        .collect()
}

pub fn kept_segments(start_ms: u64, end_ms: u64, cuts: &[[u64; 2]]) -> Vec<(f64, f64)> {
    let mut segs = vec![(start_ms, end_ms.max(start_ms + 250))];
    for &[c0, c1] in cuts {
        if c1 <= c0 {
            continue;
        }
        let mut next = Vec::new();
        for (a, b) in segs {
            if c1 <= a || c0 >= b {
                next.push((a, b));
            } else {
                if c0 > a {
                    next.push((a, c0));
                }
                if c1 < b {
                    next.push((c1, b));
                }
            }
        }
        segs = next;
    }
    segs.into_iter()
        .filter(|(a, b)| b > a)
        .map(|(a, b)| (a as f64 / 1000.0, b as f64 / 1000.0))
        .collect()
}

pub fn build_atempo_chain(speed: f64) -> String {
    let mut rem = if speed.is_finite() {
        speed.clamp(0.25, 8.0)
    } else {
        1.0
    };
    let mut parts = Vec::new();
    while rem > 2.001 {
        parts.push("atempo=2.0".to_string());
        rem /= 2.0;
    }
    while rem < 0.499 {
        parts.push("atempo=0.5".to_string());
        rem /= 0.5;
    }
    parts.push(format!("atempo={rem:.4}"));
    parts.join(",")
}

pub fn map_source_s_to_output_s(src_s: f64, segments: &[(f64, f64)], speed: f64) -> Option<f64> {
    let mut acc = 0.0;
    for &(a, b) in segments {
        if src_s < a {
            return Some(acc / speed);
        }
        if src_s <= b {
            return Some((acc + (src_s - a)) / speed);
        }
        acc += b - a;
    }
    None
}

/// The view crop for each output frame, as `sendcmd` lines for `crop@view`, written only
/// when the crop changes. Returns false when every frame shows the whole recording.
fn write_view_commands(path: &Path, plan: &RenderPlan) -> Result<bool, String> {
    use std::io::Write;
    let fps = f64::from(plan.fps.max(1));
    let mut out = std::io::BufWriter::new(
        fs::File::create(path).map_err(|e| format!("failed to write view commands: {e}"))?,
    );
    let mut last = String::new();
    let mut cropped = false;
    let frames = if plan.frames.segments.is_empty() {
        0
    } else {
        plan.total_frames()
    };
    for n in 0..frames {
        let [x, y, w, h] = plan.frame(n).visible_rect();
        cropped |= w < 1.0 - 1e-9 || h < 1.0 - 1e-9;
        let spec = format!(
            "crop@view w round(iw*{w:.7}), crop@view h round(ih*{h:.7}), crop@view x round(iw*{x:.7}), crop@view y round(ih*{y:.7})"
        );
        if spec != last {
            let t = if n == 0 { 0.0 } else { (n as f64 - 0.25) / fps };
            writeln!(out, "{t:.6} {spec};")
                .map_err(|e| format!("failed to write view commands: {e}"))?;
            last = spec;
        }
    }
    out.flush()
        .map_err(|e| format!("failed to write view commands: {e}"))?;
    Ok(cropped)
}

/// The compositor's browser bar (`browser_chrome` in `compositor.wgsl`) as an RGB image
/// `frame_w` wide and `bar_h` tall.
fn write_browser_bar_ppm(
    path: &Path,
    frame_w: u32,
    bar_h: u32,
    radius: f64,
    backdrop: &BackdropConfig,
) -> Result<(), String> {
    let ca = parse_hex_rgb(&backdrop.color_a, [15, 23, 42]);
    let luma =
        (0.2126 * f64::from(ca[0]) + 0.7152 * f64::from(ca[1]) + 0.0722 * f64::from(ca[2])) / 255.0;
    let light = luma > 0.65;
    let base = if light {
        [235.0, 235.0, 239.0]
    } else {
        [28.0, 28.0, 31.0]
    }
    .map(|c: f64| c / 255.0);
    let tint = if light { 0.0 } else { 1.0 };
    let (w, h) = (f64::from(frame_w), f64::from(bar_h));
    let pill_h = h * 0.56;
    let pill_w = (w * 0.42).min(pill_h * 18.0);
    let r = h * 0.13;
    let start = (h * 0.62).max(radius * 0.7);
    const LIGHTS: [[f64; 3]; 3] = [
        [255.0, 95.0, 87.0],
        [254.0, 188.0, 46.0],
        [40.0, 200.0, 64.0],
    ];
    let header = format!("P6\n{frame_w} {bar_h}\n255\n");
    let mut buf = Vec::with_capacity(header.len() + (frame_w * bar_h * 3) as usize);
    buf.extend_from_slice(header.as_bytes());
    for y in 0..bar_h {
        for x in 0..frame_w {
            let (px, py) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            let mix = |c: [f64; 3], to: [f64; 3], a: f64| {
                let a = a.clamp(0.0, 1.0);
                [0, 1, 2].map(|i| c[i] + (to[i] - c[i]) * a)
            };
            let mut color = mix(base, [tint; 3], 0.08 * (py - h + 1.0).clamp(0.0, 1.0));
            let pill = sdf_rounded_box(
                px - w * 0.5,
                py - h * 0.5,
                pill_w * 0.5,
                pill_h * 0.5,
                pill_h * 0.5,
            );
            color = mix(color, [tint; 3], (0.5 - pill).clamp(0.0, 1.0) * 0.07);
            for (i, light) in LIGHTS.iter().enumerate() {
                let cx = start + i as f64 * r * 3.4;
                let d = ((px - cx).powi(2) + (py - h * 0.5).powi(2)).sqrt();
                color = mix(
                    color,
                    light.map(|c| c / 255.0),
                    (r - d + 0.5).clamp(0.0, 1.0),
                );
            }
            buf.extend(color.map(|c| (c * 255.0).round().clamp(0.0, 255.0) as u8));
        }
    }
    fs::write(path, buf).map_err(|e| format!("failed to write browser bar: {e}"))
}

pub fn prepare_export_assets(
    project: &VideoProject,
    opts: &ExportOptions,
) -> Result<ExportAssets, String> {
    let dir = std::env::temp_dir().join(format!("reaper-exp-{}", Uuid::new_v4().simple()));
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("failed to create export tmpdir: {e}"))?;
    }

    let layout = opts.layout(project);
    let (out_w, out_h) = (layout.out_w, layout.out_h);
    let frame_w = layout.frame.w as u32;
    let frame_h = layout.frame.h as u32;
    let bar_h = layout.bar_h.max(0.0) as u32;
    // The frame with its browser bar: the shadow, the rounded corners and fades take both.
    let chrome = Rect {
        y: layout.frame.y - f64::from(bar_h),
        h: layout.frame.h + f64::from(bar_h),
        ..layout.frame
    };

    let backdrop_ppm = dir.join("backdrop.ppm");
    let frame_mask_pgm = dir.join("frame_mask.pgm");
    let radius = project.frame.radius * layout.scale;

    let mut image_backdrop: Option<Vec<u8>> = None;
    if project.backdrop.kind == "image" {
        if let Some(img_path) = project
            .backdrop
            .image_path
            .as_deref()
            .filter(|p| Path::new(p).is_absolute() && Path::new(p).is_file())
        {
            let input = format!("file:{img_path}");
            let blur_sigma = (project.backdrop.image_blur.clamp(0.0, 1.0) * 20.0).max(0.0);
            let vf = if blur_sigma > 0.25 {
                format!(
                    "scale={out_w}:{out_h}:force_original_aspect_ratio=increase,crop={out_w}:{out_h},gblur=sigma={blur_sigma:.1}"
                )
            } else {
                format!(
                    "scale={out_w}:{out_h}:force_original_aspect_ratio=increase,crop={out_w}:{out_h}"
                )
            };
            if let Ok(st) = crate::capture::pdeathsig_command("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "image2",
                    "-pattern_type",
                    "none",
                    "-i",
                    &input,
                    "-vf",
                    &vf,
                    "-frames:v",
                    "1",
                ])
                .arg(&backdrop_ppm)
                .status()
            {
                image_backdrop = st
                    .success()
                    .then(|| read_ppm_rgb(&backdrop_ppm, out_w, out_h))
                    .flatten();
            }
        }
    }
    write_backdrop_ppm(
        &backdrop_ppm,
        out_w,
        out_h,
        chrome,
        layout.scale,
        radius,
        project.frame.shadow,
        &project.backdrop,
        image_backdrop.as_deref(),
    )?;
    write_rounded_mask_pgm(&frame_mask_pgm, frame_w, frame_h + bar_h, radius, "rounded")?;
    let bar = if bar_h > 0 {
        let path = dir.join("browser-bar.ppm");
        write_browser_bar_ppm(&path, frame_w, bar_h, radius, &project.backdrop)?;
        Some((path, bar_h))
    } else {
        None
    };

    let webcam = &project.webcam;
    let (webcam_rect, webcam_radius, webcam_shape) = match layout.camera {
        Some(panel) => (panel, radius, "rounded"),
        None => {
            let r = format::bubble_rect(
                f64::from(out_w),
                f64::from(out_h),
                layout.safe,
                webcam,
                1.0,
                layout.scale,
            );
            let w = to_even_px(r.w);
            (
                Rect {
                    x: r.x.round(),
                    y: r.y.round(),
                    w,
                    h: w,
                },
                w * 0.14,
                webcam.shape.as_str(),
            )
        }
    };
    let webcam_mask_pgm = if webcam.enabled
        && project
            .webcam_path
            .as_deref()
            .is_some_and(|p| Path::new(p).exists())
    {
        let p = dir.join("webcam_mask.pgm");
        write_rounded_mask_pgm(
            &p,
            webcam_rect.w as u32,
            webcam_rect.h as u32,
            webcam_radius,
            webcam_shape,
        )?;
        Some(p)
    } else {
        None
    };

    let telemetry = telemetry_of(project);
    let plan = RenderPlan::new(project, layout, target_fps(opts), telemetry.as_ref());
    let edl = &plan.edl;
    let view_path = dir.join("view.cmd");
    let view_commands = write_view_commands(&view_path, &plan)?.then_some(view_path);

    let watermark = if opts.watermark.or(project.watermark).unwrap_or(true) {
        let png = dir.join("watermark.png");
        fs::write(&png, format::WATERMARK_PNG)
            .map_err(|e| format!("failed to write watermark: {e}"))?;
        Some((
            png,
            format::mark_rect(
                f64::from(out_w),
                f64::from(out_h),
                layout.safe,
                &project.webcam,
                layout.scale,
            ),
        ))
    } else {
        None
    };

    let captions_srt = if project.show_captions
        && !project.captions.is_empty()
        && ffmpeg_has_filter("subtitles")
    {
        let srt = export_captions_srt(&project.captions, edl);
        let path = dir.join("captions.srt");
        (!srt.trim().is_empty() && fs::write(&path, srt).is_ok()).then_some(path)
    } else {
        None
    };
    let caption_fonts = captions_srt.as_ref().and_then(|_| {
        let fonts = dir.join("fonts");
        fs::create_dir_all(&fonts).ok()?;
        fs::write(fonts.join("Geist.ttf"), CAPTION_FONT).ok()?;
        Some(fonts)
    });

    Ok(ExportAssets {
        dir,
        captions_srt,
        caption_fonts,
        safe: format::safe_insets(project.format.as_deref()).map(|_| layout.safe),
        backdrop_ppm,
        frame_mask_pgm,
        webcam_mask_pgm,
        out_w,
        out_h,
        frame_x: layout.frame.x as u32,
        frame_y: layout.frame.y as u32,
        frame_w,
        frame_h,
        pad: layout.pad as u32,
        webcam_rect,
        view_commands,
        bar,
        watermark,
        plan,
    })
}

/// Reads `frames` output frames of a recording from `at_s`, the way the GPU export's
/// decoders do: seek a little early, put `at_s` at zero, and let `fps` hold whichever frame
/// was showing at each output moment. A held read repeats the frame showing at `at_s`.
pub(crate) struct PlannedRead {
    pub(crate) at_s: f64,
    pub(crate) speed: f64,
    pub(crate) frames: u64,
    pub(crate) live: bool,
}

const READ_PREROLL_S: f64 = 0.5;

impl PlannedRead {
    pub(crate) fn filter(
        &self,
        args: &mut Vec<String>,
        next_input: &mut usize,
        path: &str,
        fps: u32,
        label: &str,
    ) -> String {
        self.filter_redacted(args, next_input, path, fps, label, None)
    }

    /// [`Self::filter`] with the take's redactions drawn into the source frames while their
    /// timestamps are still the source clock, before `fps` picks frames or anything scales.
    pub(crate) fn filter_redacted(
        &self,
        args: &mut Vec<String>,
        next_input: &mut usize,
        path: &str,
        fps: u32,
        label: &str,
        redact: Option<(&[crate::redact::Redaction], u32, u32)>,
    ) -> String {
        let seek = (self.at_s - READ_PREROLL_S).max(0.0);
        args.extend([
            "-ss".into(),
            format!("{seek:.6}"),
            "-i".into(),
            path.to_string(),
        ]);
        let input = *next_input;
        *next_input += 1;
        let offset = self.at_s - seek;
        let (rate, take, hold) = if self.live {
            (f64::from(fps) / self.speed.max(0.01), self.frames, 0)
        } else {
            (f64::from(fps), 1, self.frames.saturating_sub(1))
        };
        let tail = if hold > 0 {
            format!(",tpad=stop_mode=clone:stop={hold}")
        } else {
            String::new()
        };
        let rest = format!(
            "tpad=stop_mode=clone:stop=-1,fps={rate:.9}:start_time=0:round=up,trim=end_frame={take},setpts=N/{fps}/TB{tail}[{label}]"
        );
        let span_s = self.frames as f64 / f64::from(fps) * self.speed.max(0.01);
        let overlapping: Vec<crate::redact::Redaction> = redact
            .map(|(list, _, _)| {
                list.iter()
                    .filter(|r| {
                        r.from_ms / 1000.0 < self.at_s + span_s + 1.0
                            && r.to_ms / 1000.0 > self.at_s - 1.0
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        match redact {
            Some((_, w, h)) if !overlapping.is_empty() => {
                let chain = crate::redact::ffmpeg_chain(
                    &overlapping,
                    w,
                    h,
                    self.at_s,
                    &format!("{label}src"),
                    &format!("{label}red"),
                );
                format!(
                    "[{input}:v]setpts=PTS-{offset:.6}/TB[{label}src];{chain};[{label}red]{rest}"
                )
            }
            _ => format!("[{input}:v]setpts=PTS-{offset:.6}/TB,{rest}"),
        }
    }
}

fn to_even_px(v: f64) -> f64 {
    ((v / 2.0).round() * 2.0).max(2.0)
}

fn target_fps(opts: &ExportOptions) -> u32 {
    match opts.preset {
        ExportPreset::Gif => opts.fps.clamp(10, 20),
        _ => opts.fps.clamp(15, 120),
    }
}

pub fn build_nvenc_export_args(
    project: &VideoProject,
    opts: &ExportOptions,
    out_path: &Path,
    assets: &ExportAssets,
    has_audio: bool,
) -> Result<Vec<String>, String> {
    build_export_args_with_encoder(project, opts, out_path, assets, has_audio, None, false)
}

fn build_export_args_with_encoder(
    project: &VideoProject,
    opts: &ExportOptions,
    out_path: &Path,
    assets: &ExportAssets,
    has_audio: bool,
    mixed_audio: Option<&Path>,
    software_fallback: bool,
) -> Result<Vec<String>, String> {
    let edl = reaper_audio::EditDecisionList::build_with_ramps(
        project.trim.start_ms,
        project.trim.end_ms,
        &project.trim.cuts,
        project.trim.speed,
        &project.trim.speed_ramps,
    );
    let timed_segs: Vec<(f64, f64, f64)> = edl
        .effective_timed_segments()
        .into_iter()
        .map(|(a, b, spd)| (a as f64 / 1000.0, b as f64 / 1000.0, spd))
        .collect();
    if timed_segs.is_empty() {
        return Err("all footage is cut; nothing left to export".into());
    }
    let target_fps = target_fps(opts);
    let plan = reaper_scene::FramePlan::new(&edl, target_fps);
    let redactions = crate::redact::redactions_of(project);

    let out_duration_s = (edl.output_duration_ms as f64 / 1000.0).max(0.1);
    let mut args = vec![
        "-y".into(),
        "-loop".into(),
        "1".into(),
        "-framerate".into(),
        target_fps.to_string(),
        "-t".into(),
        format!("{out_duration_s:.3}"),
        "-i".into(),
        assets.backdrop_ppm.to_string_lossy().into_owned(),
    ];
    let mut fc = Vec::new();
    let mut next_input = 1usize;
    let mut concat_in = String::new();
    for (i, seg) in plan.segments.iter().enumerate() {
        let read = PlannedRead {
            at_s: seg.start_ms as f64 / 1000.0,
            speed: seg.speed,
            frames: seg.end_frame - seg.first_frame,
            live: true,
        };
        fc.push(read.filter_redacted(
            &mut args,
            &mut next_input,
            &project.video_path,
            target_fps,
            &format!("vs{i}"),
            Some((&redactions, project.width, project.height)),
        ));
        concat_in.push_str(&format!("[vs{i}]"));
    }
    fc.push(format!(
        "{concat_in}concat=n={}:v=1:a=0[vcut]",
        plan.segments.len()
    ));
    let v_src_label = "vcut";
    let mask_input = next_input;
    args.extend([
        "-i".into(),
        assets.frame_mask_pgm.to_string_lossy().into_owned(),
    ]);
    next_input += 1;

    let webcam_pair = project
        .webcam_path
        .as_ref()
        .zip(assets.webcam_mask_pgm.as_ref());
    let mut webcam_inputs = None;
    if let Some((webcam_path, mask_pgm)) = webcam_pair {
        let runs = reaper_scene::camera_runs(project.camera_sync.as_ref(), &plan);
        let mut wcat = String::new();
        for (i, run) in runs.iter().enumerate() {
            let read = PlannedRead {
                at_s: run.camera_ms / 1000.0,
                speed: run.speed,
                frames: run.frames(),
                live: run.live,
            };
            fc.push(read.filter(
                &mut args,
                &mut next_input,
                webcam_path,
                target_fps,
                &format!("ws{i}"),
            ));
            wcat.push_str(&format!("[ws{i}]"));
        }
        fc.push(format!("{wcat}concat=n={}:v=1:a=0[wcut]", runs.len()));
        args.extend(["-i".into(), mask_pgm.to_string_lossy().into_owned()]);
        webcam_inputs = Some(next_input);
        next_input += 1;
    }

    let mixed_input = mixed_audio.map(|path| {
        args.extend(["-i".into(), path.to_string_lossy().into_owned()]);
        next_input += 1;
        next_input - 1
    });
    let source_audio_input = (has_audio && mixed_audio.is_none()).then(|| {
        args.extend(["-i".into(), project.video_path.clone()]);
        next_input += 1;
        next_input - 1
    });
    let watermark_input = next_input;
    if let Some((png, _)) = &assets.watermark {
        args.extend(["-i".into(), png.to_string_lossy().into_owned()]);
        next_input += 1;
    }
    let bar_input = assets.bar.as_ref().map(|(ppm, _)| {
        args.extend([
            "-loop".into(),
            "1".into(),
            "-framerate".into(),
            target_fps.to_string(),
            "-t".into(),
            format!("{out_duration_s:.3}"),
            "-i".into(),
            ppm.to_string_lossy().into_owned(),
        ]);
        next_input += 1;
        next_input - 1
    });
    let cursor_input = assets.plan.draws_cursor().then(|| {
        args.extend([
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "ya8".into(),
            "-video_size".into(),
            format!("{}x{}", assets.frame_w, assets.frame_h),
            "-framerate".into(),
            target_fps.to_string(),
            "-i".into(),
            "pipe:0".into(),
        ]);
        next_input += 1;
        next_input - 1
    });

    let mut v_chain = Vec::new();
    if let Some(commands) = &assets.view_commands {
        v_chain.push(format!(
            "format=rgba,sendcmd=f={},crop@view=w=iw:h=ih:x=0:y=0:exact=1",
            ffmpeg_filter_value(&commands.to_string_lossy())
        ));
    }
    v_chain.push(format!(
        "scale={}:{}:flags=lanczos",
        assets.frame_w, assets.frame_h
    ));
    v_chain.push("setpts=PTS-STARTPTS".into());
    let edge_fade_s = match project.transition.as_str() {
        "fade" | "dissolve" => (out_duration_s * 0.18).clamp(0.08, 0.36),
        "zoom-punch" => (out_duration_s * 0.12).clamp(0.08, 0.16),
        _ => 0.0,
    };

    v_chain.push("format=rgba".into());
    fc.push(format!("[{v_src_label}]{}[fg0]", v_chain.join(",")));
    let mut fg = "fg0".to_string();
    if let Some(cursor) = cursor_input {
        fc.push(format!(
            "[{cursor}:v]format=rgba[cur];[{fg}][cur]overlay=0:0:format=rgb:eof_action=pass[fgc]"
        ));
        fg = "fgc".into();
    }
    if let (Some(index), Some((_, bar_h))) = (bar_input, &assets.bar) {
        fc.push(format!(
            "[{fg}]pad=w={w}:h={h}:x=0:y={bar_h}[fgp];[{index}:v]format=rgba[bar];[fgp][bar]overlay=0:0:format=rgb[fgb]",
            w = assets.frame_w,
            h = assets.frame_h + bar_h,
        ));
        fg = "fgb".into();
    }
    fc.push(format!("[{fg}]null[fg]"));
    fc.push(format!("[{mask_input}:v]format=gray[mask]"));
    if edge_fade_s > 0.0 {
        let fade_out_st = (out_duration_s - edge_fade_s).max(0.0);
        fc.push(format!(
            "[fg][mask]alphamerge,fade=t=in:st=0:d={edge_fade_s:.3}:alpha=1,fade=t=out:st={fade_out_st:.3}:d={edge_fade_s:.3}:alpha=1[fg_round]"
        ));
    } else {
        fc.push("[fg][mask]alphamerge[fg_round]".into());
    }
    let cut_windows = cut_transition_windows(&edl, &project.transition);
    let dissolve_cuts = project.transition == "dissolve" && !cut_windows.is_empty();
    let bg_split = if dissolve_cuts {
        let extra: String = (0..cut_windows.len())
            .map(|i| format!("[bgx{i}]"))
            .collect();
        format!(",split={}[bg]{extra}", cut_windows.len() + 1)
    } else {
        "[bg]".into()
    };
    fc.push(format!(
        "[0:v]format=rgba{bg_split};[bg][fg_round]overlay={x}:{y}:shortest=1[comp0]",
        x = assets.frame_x,
        y = assets.frame_y - assets.bar.as_ref().map_or(0, |(_, h)| *h),
    ));

    let composed_label = if let Some(wc_mask_input) = webcam_inputs {
        let ww = assets.webcam_rect.w as u32;
        let wh = assets.webcam_rect.h as u32;
        let wx = assets.webcam_rect.x as i32;
        let wy = assets.webcam_rect.y as i32;
        let flip = if project.webcam.mirror { "hflip," } else { "" };
        fc.push(format!(
            "[wcut]setpts=PTS-STARTPTS,{flip}scale={ww}:{wh}:force_original_aspect_ratio=increase,crop={ww}:{wh},format=rgba[wc_raw]"
        ));
        fc.push(format!("[{wc_mask_input}:v]format=gray[wc_mask]"));
        fc.push("[wc_raw][wc_mask]alphamerge[wc_bubble]".into());
        fc.push(format!(
            "[comp0][wc_bubble]overlay={wx}:{wy}:eof_action=pass:ts_sync_mode=nearest[comp1]"
        ));
        "comp1"
    } else {
        "comp0"
    };
    let mut cut_label = composed_label.to_string();
    for (i, &(a, peak, b)) in cut_windows.iter().enumerate() {
        let (layer, strength) = if dissolve_cuts {
            (format!("[bgx{i}]format=rgba"), 0.78)
        } else {
            (
                format!(
                    "color=c=black:s={}x{}:r={target_fps}:d={out_duration_s:.3},format=rgba",
                    assets.out_w, assets.out_h
                ),
                0.96,
            )
        };
        fc.push(format!(
            "{layer},fade=t=in:st={a:.3}:d={din:.3}:alpha=1,fade=t=out:st={peak:.3}:d={dout:.3}:alpha=1,colorchannelmixer=aa={strength}[cutl{i}];[{cut_label}][cutl{i}]overlay=0:0:enable='between(t,{a:.3},{b:.3})'[cutfx{i}]",
            din = (peak - a).max(0.001),
            dout = (b - peak).max(0.001),
        ));
        cut_label = format!("cutfx{i}");
    }
    let composed_label = cut_label.as_str();

    let captioned_label = if let Some(srt) = assets.captions_srt.as_ref().filter(|p| p.is_file()) {
        let style = subtitle_force_style(
            &project.caption_style,
            &CaptionPlacement {
                out_w: assets.out_w,
                out_h: assets.out_h,
                frame: Rect {
                    x: f64::from(assets.frame_x),
                    y: f64::from(assets.frame_y),
                    w: f64::from(assets.frame_w),
                    h: f64::from(assets.frame_h),
                },
                safe: assets.safe,
                mark: assets.watermark.as_ref().map(|(_, r)| *r),
            },
        );
        let fonts = assets
            .caption_fonts
            .as_ref()
            .map(|d| format!(":fontsdir={}", ffmpeg_filter_value(&d.to_string_lossy())))
            .unwrap_or_default();
        fc.push(format!(
            "[{composed_label}]subtitles=filename={}{fonts}:force_style={}[comp_cap]",
            ffmpeg_filter_value(&srt.to_string_lossy()),
            ffmpeg_filter_value(&style)
        ));
        "comp_cap"
    } else {
        composed_label
    };

    let final_v_label = if let Some((_, mark)) = &assets.watermark {
        fc.push(format!(
            "[{watermark_input}:v]scale={w}:{h}:flags=lanczos,format=rgba[mark];[{captioned_label}][mark]overlay={x}:{y}[marked]",
            w = mark.w,
            h = mark.h,
            x = mark.x,
            y = mark.y,
        ));
        "marked"
    } else {
        captioned_label
    };

    if opts.preset == ExportPreset::Gif {
        fc.push(format!(
            "[{final_v_label}]fps={target_fps},split[g0][g1];[g0]palettegen=stats_mode=diff[gp];[g1][gp]paletteuse=dither=bayer:bayer_scale=3[vout]"
        ));
    } else {
        fc.push(format!("[{final_v_label}]fps={target_fps}[vout]"));
    }

    let map_audio = (has_audio || mixed_audio.is_some()) && opts.preset != ExportPreset::Gif;
    let multi_seg = timed_segs.len() > 1 || edl.has_variable_speed();
    let speed = timed_segs[0].2;
    if let Some(index) = mixed_input.filter(|_| map_audio) {
        fc.push(format!(
            "[{index}:a:0]apad=whole_dur={out_duration_s:.6},atrim=end={out_duration_s:.6}[aout]"
        ));
    } else if let Some(src) = source_audio_input.filter(|_| map_audio) {
        if multi_seg {
            let mut aconcat_in = String::new();
            for (i, &(a, b, seg_speed)) in timed_segs.iter().enumerate() {
                let tempo = if (seg_speed - 1.0).abs() > 0.01 {
                    format!(",{}", build_atempo_chain(seg_speed))
                } else {
                    String::new()
                };
                fc.push(format!(
                    "[{src}:a]atrim=start={a:.3}:end={b:.3},asetpts=PTS-STARTPTS{tempo}[as{i}]"
                ));
                aconcat_in.push_str(&format!("[as{i}]"));
            }
            fc.push(format!(
                "{aconcat_in}concat=n={}:v=0:a=1[aout]",
                timed_segs.len()
            ));
        } else {
            let (a, b) = (timed_segs[0].0, timed_segs[0].1);
            let tempo = if (speed - 1.0).abs() > 0.01 {
                format!(",{}", build_atempo_chain(speed))
            } else {
                String::new()
            };
            fc.push(format!(
                "[{src}:a]atrim=start={a:.3}:end={b:.3},asetpts=PTS-STARTPTS{tempo}[aout]"
            ));
        }
    }

    args.extend([
        "-filter_complex".into(),
        fc.join(";"),
        "-map".into(),
        "[vout]".into(),
    ]);
    if map_audio {
        args.extend(["-map".into(), "[aout]".into()]);
    }
    args.extend(["-t".into(), format!("{out_duration_s:.3}")]);

    let (codec, preset, pix_fmt, quality, audio_codec, audio_bps) =
        match (opts.preset, software_fallback) {
            (ExportPreset::Gif, _) => {
                args.extend([
                    "-loop".into(),
                    "0".into(),
                    out_path.to_string_lossy().into_owned(),
                ]);
                return Ok(args);
            }
            (_, true) => ("libx264", "veryfast", "yuv420p", "19", "aac", 192_000),
            (ExportPreset::Share, false) => ("h264_nvenc", "p6", "yuv420p", "19", "aac", 192_000),
            (ExportPreset::Sharp, false) => ("hevc_nvenc", "p6", "p010le", "18", "aac", 256_000),
            (ExportPreset::Showcase, false) => {
                ("av1_nvenc", "p6", "p010le", "20", "libopus", 192_000)
            }
        };
    args.extend([
        "-c:v".into(),
        codec.into(),
        "-preset".into(),
        preset.into(),
        "-pix_fmt".into(),
        pix_fmt.into(),
        "-movflags".into(),
        "+faststart".into(),
    ]);
    if let Some(limit) = opts.max_size_mb {
        if !software_fallback {
            args.extend(["-rc".into(), "vbr".into()]);
        }
        args.extend(video_bitrate_args(video_bitrate_budget(
            limit,
            out_duration_s,
            if map_audio { audio_bps } else { 0 },
        )?));
    } else if let Some(bps) = opts.video_bitrate.filter(|&b| b > 0) {
        if !software_fallback {
            args.extend(["-rc".into(), "vbr".into()]);
        }
        args.extend(video_bitrate_args(bps));
    } else {
        let quality_flag = if software_fallback { "-crf" } else { "-cq" };
        args.extend([quality_flag.into(), quality.into()]);
    }
    if map_audio {
        args.extend([
            "-c:a".into(),
            audio_codec.into(),
            "-b:a".into(),
            audio_bps.to_string(),
        ]);
    }

    args.push(out_path.to_string_lossy().into_owned());
    Ok(args)
}

/// Removes orphaned Reaper temp artifacts in `dir` owned by the current user and older than
/// `max_age`, without touching active jobs or other users' files.
pub fn sweep_stale_temp_files(dir: &Path, max_age: std::time::Duration) -> usize {
    use std::os::unix::fs::MetadataExt;
    const PREFIXES: &[&str] = &[
        "reaper-job-",
        "reaper-gif-frames-",
        "reaper-gif-palette-",
        "reaper-encoder-probe-",
        "reaper-render-audio-",
        "reaper-export-",
        "reaper-exp-",
        "reaper-stt-",
        "reaper-mcp-sheet-",
        "reaper-frame-",
    ];
    let my_uid = rustix::process::getuid().as_raw();
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut swept = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !PREFIXES.iter().any(|prefix| name_str.starts_with(prefix)) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.uid() != my_uid {
            continue;
        }
        let stale = meta
            .modified()
            .ok()
            .and_then(|mtime| mtime.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if !stale {
            continue;
        }
        let removed = if meta.is_dir() {
            fs::remove_dir_all(&path).is_ok()
        } else {
            fs::remove_file(&path).is_ok()
        };
        if removed {
            swept += 1;
        }
    }
    swept
}

pub fn export_video(project: &VideoProject, opts: &ExportOptions) -> Result<ExportResult, String> {
    let never_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    export_video_with_progress(project, opts, &never_cancel, |_| {})
}

pub fn export_video_with_progress<F>(
    project: &VideoProject,
    opts: &ExportOptions,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_progress: F,
) -> Result<ExportResult, String>
where
    F: FnMut(ExportProgress),
{
    export_video_checked(project, opts, false, cancel, on_progress).map_err(|e| e.message())
}

/// Exports `project`, on the GPU when it can. The ffmpeg fallback runs when no GPU worker
/// is installed or the worker found no usable GPU, but only after `accept_gaps` when the
/// fallback would leave effects out ([`ExportFailure::NeedsConsent`] lists them).
pub fn export_video_checked<F>(
    project: &VideoProject,
    opts: &ExportOptions,
    accept_gaps: bool,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut on_progress: F,
) -> Result<ExportResult, ExportFailure>
where
    F: FnMut(ExportProgress),
{
    use std::sync::atomic::Ordering;

    project.check_reader()?;
    if !Path::new(&project.video_path).exists() {
        return Err("source video file does not exist on disk".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(EXPORT_CANCELLED.into());
    }
    let size_limit = opts.max_size_mb.map(export_size_limit_bytes).transpose()?;
    let dir = exports_dir();
    let ext = match opts.preset {
        ExportPreset::Gif => "gif",
        _ => "mp4",
    };
    let stem = opts
        .output_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect::<String>()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("reaper-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let out_path: PathBuf = unique_export_path(&dir, &stem, ext);
    let tmp_path: PathBuf = dir.join(format!(".{stem}-{}.{ext}", Uuid::new_v4().simple()));

    // Primary path: short-lived encoder-agnostic wgpu compositor + reaper-audio DSP worker
    // (covers Share/Sharp/Showcase AND GIF so cursors, clicks, and zooms are never dropped).
    let resolved = opts.resolve(project);
    let project = &resolved;
    let mut gpu_error = None;
    if let Some(worker) = find_gpu_render_worker() {
        match run_gpu_worker(&worker, project, opts, &tmp_path, cancel, &mut on_progress)? {
            WorkerOutcome::Rendered => {
                let size = publish_video_export(&tmp_path, &out_path, size_limit)?;
                on_progress(ExportProgress {
                    frame: 1,
                    total_frames: 1,
                    percent: 100.0,
                    elapsed_ms: 0,
                    eta_ms: Some(0),
                    stage: "done".into(),
                    bytes: size,
                });
                return Ok(ExportResult {
                    output_path: out_path.to_string_lossy().into_owned(),
                    size_bytes: size,
                    preset: opts.preset,
                    fallback: false,
                });
            }
            WorkerOutcome::Unavailable(reason) => gpu_error = Some(reason),
            WorkerOutcome::Skipped => {}
        }
    }

    let gaps = fallback_gaps(project, telemetry_of(project).as_ref());
    if !gaps.is_empty() && !accept_gaps {
        return Err(ExportFailure::NeedsConsent { gpu_error, gaps });
    }
    render_with_ffmpeg_progress(project, opts, &tmp_path, cancel, &mut on_progress)?;

    let size = publish_video_export(&tmp_path, &out_path, size_limit)?;
    Ok(ExportResult {
        output_path: out_path.to_string_lossy().into_owned(),
        size_bytes: size,
        preset: opts.preset,
        fallback: true,
    })
}

/// One frame of the recording at `t_ms` as a PNG in a private temp file (swept by
/// [`sweep_stale_temp_files`]): the raw source, before framing, zooms, camera and captions.
pub fn extract_source_frame(project: &VideoProject, t_ms: u64) -> Result<PathBuf, String> {
    let safe_id = crate::project::validate_project_id(&project.id)?;
    let out = std::env::temp_dir().join(format!(
        "reaper-frame-{safe_id}-{t_ms}-{}.png",
        Uuid::new_v4().simple()
    ));
    let ok = crate::capture::pdeathsig_command("ffmpeg")
        .args(["-y", "-loglevel", "error", "-ss"])
        .arg(format!("{:.3}", t_ms as f64 / 1000.0))
        .arg("-i")
        .arg(&project.video_path)
        .args(["-frames:v", "1"])
        .arg(&out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok && out.is_file() {
        Ok(out)
    } else {
        let _ = fs::remove_file(&out);
        Err("failed to extract frame".into())
    }
}

pub const MONITOR_SLIDE: f64 = 0.14;
pub const MONITOR_SPRING: f64 = 8.0;

pub fn monitor_direction(from: &MonitorTrack, to: &MonitorTrack) -> (f64, f64) {
    let centre = |track: &MonitorTrack| {
        (
            f64::from(track.x) + f64::from(track.logical_width.unwrap_or(track.width)) / 2.0,
            f64::from(track.y) + f64::from(track.logical_height.unwrap_or(track.height)) / 2.0,
        )
    };
    let (a, b) = (centre(from), centre(to));
    let delta = (b.0 - a.0, b.1 - a.1);
    let length = delta.0.hypot(delta.1);
    if length > 1e-6 {
        (delta.0 / length, delta.1 / length)
    } else {
        (1.0, 0.0)
    }
}

#[derive(Debug)]
struct MonitorPart {
    from: usize,
    to: Option<usize>,
    start: u64,
    end: u64,
}

fn monitor_parts(project: &VideoProject, fps: u32) -> Vec<MonitorPart> {
    let index = |name: &str| {
        project
            .monitor_tracks
            .iter()
            .position(|monitor| monitor.name == name)
    };
    let frame = |ms: u64| ms.saturating_mul(u64::from(fps)).div_ceil(1000);
    let limit = frame(project.duration_ms.max(project.trim.end_ms));
    let mut switches: Vec<_> = project
        .monitor_switches
        .iter()
        .filter_map(|change| {
            Some((
                change.t_ms,
                index(&change.from_monitor)?,
                index(&change.to_monitor)?,
            ))
        })
        .collect();
    switches.sort_by_key(|switch| switch.0);
    let mut active = switches.first().map_or(0, |switch| switch.1);
    let mut next_frame = 0;
    let mut parts = Vec::new();
    let mut add = |from, to, start, end| {
        if end > start {
            parts.push(MonitorPart {
                from,
                to,
                start,
                end,
            });
        }
    };
    for (i, &(ms, _, incoming)) in switches.iter().enumerate() {
        let start = frame(ms).min(limit);
        if start >= limit {
            break;
        }
        if incoming == active {
            continue;
        }
        let end_ms = ms.saturating_add(project.monitor_transition_ms);
        let end_ms = switches
            .get(i + 1)
            .map_or(end_ms, |next| end_ms.min(next.0));
        let end = frame(end_ms).min(limit);
        add(active, None, next_frame, start);
        add(active, Some(incoming), start, end);
        active = incoming;
        next_frame = end;
    }
    add(active, None, next_frame, limit);
    parts
}

fn xfade_slide(dx: f64, dy: f64) -> String {
    // xfade's P runs from one to zero. Match the critically damped Studio spring.
    let w = MONITOR_SPRING;
    let norm = 1.0 - (1.0 + w) * (-w).exp();
    let progress = format!("((1-(1+{w}*(1-P))*exp(-{w}*(1-P)))/{norm:.12})");
    let x_old = format!("clip(X+{:.9}*W*ld(0),0,W-1)", dx * MONITOR_SLIDE);
    let y_old = format!("clip(Y+{:.9}*H*ld(0),0,H-1)", dy * MONITOR_SLIDE);
    let x_new = format!("clip(X-{:.9}*W*(1-ld(0)),0,W-1)", dx * MONITOR_SLIDE);
    let y_new = format!("clip(Y-{:.9}*H*(1-ld(0)),0,H-1)", dy * MONITOR_SLIDE);
    let sample = |source, x, y| {
        format!("if(eq(PLANE,0),{source}0({x},{y}),if(eq(PLANE,1),{source}1({x},{y}),{source}2({x},{y})))")
    };
    format!(
        "st(0,{progress});(1-ld(0))*{}+ld(0)*{}",
        sample("a", x_old, y_old),
        sample("b", x_new, y_new)
    )
}

fn render_follow_source(
    project: &VideoProject,
    fps: u32,
    output: &Path,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    let mut cmd = crate::capture::pdeathsig_command("ffmpeg");
    cmd.args([
        "-nostdin",
        "-v",
        "error",
        "-y",
        "-filter_complex_threads",
        "1",
    ]);
    for track in &project.monitor_tracks {
        cmd.arg("-i").arg(&track.video_path);
    }

    let to_s = |frame: u64| frame as f64 / f64::from(fps);
    let (w, h) = (
        project.width.max(2).next_multiple_of(2),
        project.height.max(2).next_multiple_of(2),
    );
    let parts = monitor_parts(project, fps);
    let mut graph = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let len = part.end - part.start;
        let normalize = |index: usize, label: &str| {
            let offset = project.monitor_tracks[index]
                .first_frame_offset_ms
                .unwrap_or_default() as f64
                / 1000.0;
            let seek = (to_s(part.start) - offset).max(0.0);
            let hold = (offset - to_s(part.start)).max(0.0);
            format!(
                "[{index}:v]trim=start={seek:.9},setpts=PTS-STARTPTS,\
                scale={w}:{h}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=lanczos,\
                pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:black,setsar=1,format=yuv444p,\
                tpad=start_duration={hold:.9}:start_mode=clone:stop=-1:stop_mode=clone,\
                fps={fps}:start_time=0:round=up,trim=end_frame={len},setpts=PTS-STARTPTS[{label}]"
            )
        };
        if let Some(next) = part.to.filter(|_| len >= 2) {
            graph.push(normalize(part.from, &format!("old{i}")));
            graph.push(normalize(next, &format!("new{i}")));
            let (dx, dy) = monitor_direction(
                &project.monitor_tracks[part.from],
                &project.monitor_tracks[next],
            );
            let expr = xfade_slide(dx, dy);
            graph.push(format!(
                "[old{i}][new{i}]xfade=transition=custom:duration={:.9}:offset=0:expr='{expr}',trim=end_frame={len}[part{i}]",
                to_s(len)
            ));
        } else {
            graph.push(normalize(part.from, &format!("part{i}")));
        }
    }
    if parts.is_empty() {
        return Err("Follow recording has no frames".into());
    }
    let inputs = (0..parts.len())
        .map(|i| format!("[part{i}]"))
        .collect::<String>();
    graph.push(format!("{inputs}concat=n={}:v=1:a=0[follow]", parts.len()));

    let graph_path = output.with_extension("filter");
    write_private_file(&graph_path, graph.join(";\n").as_bytes())
        .map_err(|error| format!("could not stage the monitor render plan: {error}"))?;
    cmd.arg("-/filter_complex")
        .arg(graph_path)
        .args(["-map", "[follow]", "-c:v", "ffv1", "-level", "3", "-an"])
        .arg(output);
    let result = run_cancellable(&mut cmd, cancel, None, None)
        .map_err(|error| cancelled_or(error, output, "monitor transition render failed"))?;
    if !result.status.success() {
        return Err(String::from_utf8_lossy(&result.stderr).trim().to_owned());
    }
    Ok(())
}

enum WorkerOutcome {
    Rendered,
    /// The worker found no usable GPU; the reason, for the person exporting.
    Unavailable(String),
    /// The job could not be handed to the worker; the fallback takes it.
    Skipped,
}

/// Runs the GPU worker on `project`, writing `tmp_path`.
fn run_gpu_worker<F>(
    worker: &Path,
    project: &VideoProject,
    opts: &ExportOptions,
    tmp_path: &Path,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_progress: &mut F,
) -> Result<WorkerOutcome, ExportFailure>
where
    F: FnMut(ExportProgress),
{
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let proj_tmp =
        std::env::temp_dir().join(format!("reaper-job-{}.json", Uuid::new_v4().simple()));
    if let Ok(json) = serde_json::to_string(project) {
        if write_private_file(&proj_tmp, json.as_bytes()).is_ok() {
            let preset_name = match opts.preset {
                ExportPreset::Share => "share",
                ExportPreset::Showcase => "showcase",
                ExportPreset::Sharp => "sharp",
                ExportPreset::Gif => "gif",
            };
            let mut cmd = crate::capture::pdeathsig_command(&worker.to_string_lossy());
            cmd.arg(&proj_tmp)
                .arg(tmp_path)
                .arg(preset_name)
                .arg(opts.fps.clamp(24, 120).to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            if opts.max_height.is_some() || opts.max_size_mb.is_some() {
                cmd.arg(opts.max_height.unwrap_or_default().to_string());
            }
            if let Some(limit) = opts.max_size_mb {
                cmd.arg(limit.to_string());
            }
            if let Some(h) = opts.canvas_height {
                cmd.arg("--canvas-height").arg(h.to_string());
            }
            if let Some(bps) = opts.video_bitrate {
                cmd.arg("--bitrate").arg(bps.to_string());
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    let _ = fs::remove_file(&proj_tmp);
                    let _ = fs::remove_file(tmp_path);
                    return Err(format!("failed to launch reaper-render: {e}").into());
                }
            };
            let child_pid = child.id();
            let done = Arc::new(AtomicBool::new(false));
            let watcher_done = Arc::clone(&done);
            let watcher_cancel = Arc::clone(cancel);
            let watcher = std::thread::spawn(move || {
                while !watcher_done.load(Ordering::Relaxed) {
                    if watcher_cancel.load(Ordering::Relaxed) {
                        if let Ok(raw) = i32::try_from(child_pid) {
                            if let Some(pid) = rustix::process::Pid::from_raw(raw) {
                                let _ = rustix::process::kill_process(
                                    pid,
                                    rustix::process::Signal::TERM,
                                );
                            }
                        }
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            });
            let mut last_err = String::new();
            if let Some(stderr) = child.stderr.take() {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(payload) = line.strip_prefix("REAPER_PROGRESS ") {
                        if let Ok(progress) = serde_json::from_str::<ExportProgress>(payload) {
                            on_progress(progress);
                        }
                    } else if !line.trim().is_empty() {
                        last_err = line;
                    }
                }
            }
            let status = child.wait();
            done.store(true, Ordering::Relaxed);
            let _ = watcher.join();
            let _ = fs::remove_file(&proj_tmp);
            if cancel.load(Ordering::Relaxed) {
                let _ = fs::remove_file(tmp_path);
                return Err(EXPORT_CANCELLED.into());
            }
            match status {
                Ok(st) if st.success() && tmp_path.exists() => {
                    return Ok(WorkerOutcome::Rendered);
                }
                Ok(st) => {
                    let _ = fs::remove_file(tmp_path);
                    let tail = if last_err.is_empty() {
                        "reaper-render exited with an error"
                    } else {
                        last_err.as_str()
                    };
                    if st.code() != Some(GPU_UNAVAILABLE_EXIT) {
                        return Err(format!("reaper-render failed: {tail}").into());
                    }
                    return Ok(WorkerOutcome::Unavailable(tail.to_string()));
                }
                Err(e) => {
                    let _ = fs::remove_file(tmp_path);
                    return Err(format!("reaper-render wait failed: {e}").into());
                }
            }
        }
    }
    Ok(WorkerOutcome::Skipped)
}

/// The fallback when no Vulkan worker is installed: one ffmpeg filtergraph with the same
/// layout, reframe track and mark as the GPU export, writing `tmp_path`.
pub fn render_with_ffmpeg(
    project: &VideoProject,
    opts: &ExportOptions,
    tmp_path: &Path,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Result<(), String> {
    render_with_ffmpeg_progress(project, opts, tmp_path, cancel, &mut |_| {})
}

/// The fallback's progress: ffmpeg's own frame count against the plan's frames.
fn fallback_progress(
    stage: &str,
    frame: u64,
    total: u64,
    started: std::time::Instant,
) -> ExportProgress {
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let done = frame.min(total);
    let percent = if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64 * 100.0).min(99.0)
    };
    let eta_ms = (done > 0 && total > done).then(|| elapsed_ms.saturating_mul(total - done) / done);
    ExportProgress {
        frame: done,
        total_frames: total,
        percent,
        elapsed_ms,
        eta_ms,
        stage: stage.into(),
        bytes: 0,
    }
}

/// [`render_with_ffmpeg`], reporting the audio stage and then each frame ffmpeg writes.
/// Why the fallback refuses a take: it can't redact each screen before following them.
pub const REDACTIONS_NEED_GPU: &str = "Redactions on a take with several screens need the GPU renderer, which isn't available. Nothing was exported.";

pub fn render_with_ffmpeg_progress(
    project: &VideoProject,
    opts: &ExportOptions,
    tmp_path: &Path,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_progress: &mut dyn FnMut(ExportProgress),
) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    project.check_reader()?;
    let follows_monitors = project.monitor_tracks.len() > 1 && !project.monitor_switches.is_empty();
    if follows_monitors && !crate::redact::redactions_of(project).is_empty() {
        return Err(REDACTIONS_NEED_GPU.into());
    }
    let started = std::time::Instant::now();
    let assets = prepare_export_assets(project, opts)?;
    let total = assets.plan.total_frames();
    let source = Path::new(&project.video_path);
    let owned_mix = crate::project::owned_voiceovers(&project.audio_mix);
    let mixed_audio = if opts.preset != ExportPreset::Gif
        && reaper_audio::has_unmuted_source_audio(source, &owned_mix, &project.audio_tracks)
            .map_err(|e| e.to_string())?
    {
        let edl = reaper_audio::EditDecisionList::build_with_ramps(
            project.trim.start_ms,
            project.trim.end_ms,
            &project.trim.cuts,
            project.trim.speed,
            &project.trim.speed_ramps,
        );
        if edl.segments_ms.is_empty() {
            return Err("all footage is cut; nothing left to export".into());
        }
        let mix = assets.dir.join("studio-audio.opus");
        on_progress(fallback_progress("audio", 0, total, started));
        reaper_audio::render_studio_mix_cancellable(
            source,
            &edl,
            &owned_mix,
            &project.audio_tracks,
            &mix,
            cancel,
        )
        .map_err(|e| {
            if cancel.load(Ordering::Relaxed) {
                EXPORT_CANCELLED.to_string()
            } else {
                format!("rendering Studio audio mix: {e}")
            }
        })?;
        Some(mix)
    } else {
        None
    };
    let followed;
    let project = if project.monitor_tracks.len() > 1 && !project.monitor_switches.is_empty() {
        let path = assets.dir.join("monitor-follow.mkv");
        // Samples stay on the original source clock until the normal edit/export pass.
        render_follow_source(
            project,
            project.fps.max(target_fps(opts)).max(1),
            &path,
            cancel,
        )?;
        followed = VideoProject {
            video_path: path.to_string_lossy().into_owned(),
            ..project.clone()
        };
        &followed
    } else {
        project
    };
    let args = build_export_args_with_encoder(
        project,
        opts,
        tmp_path,
        &assets,
        false,
        mixed_audio.as_deref(),
        false,
    )?;

    if cancel.load(Ordering::Relaxed) {
        return Err(EXPORT_CANCELLED.into());
    }
    let cursor = |out: &mut dyn std::io::Write| feed_cursor_layer(&assets, out);
    let feed: Option<Feed<'_>> = assets.plan.draws_cursor().then_some(&cursor);
    let stage = if opts.preset == ExportPreset::Gif {
        "gif"
    } else {
        "video"
    };
    on_progress(fallback_progress(stage, 0, total, started));
    let mut frames = |frame: u64| on_progress(fallback_progress(stage, frame, total, started));
    let mut out = run_cancellable(
        crate::capture::pdeathsig_command("ffmpeg")
            .args(["-progress", "pipe:1", "-nostats"])
            .args(&args),
        cancel,
        feed,
        Some(&mut frames),
    )
    .map_err(|e| cancelled_or(e, tmp_path, "ffmpeg failed"))?;

    if !out.status.success() && opts.preset != ExportPreset::Gif {
        let _ = fs::remove_file(tmp_path);
        let sw_args = build_export_args_with_encoder(
            project,
            opts,
            tmp_path,
            &assets,
            false,
            mixed_audio.as_deref(),
            true,
        )?;
        out = run_cancellable(
            crate::capture::pdeathsig_command("ffmpeg")
                .args(["-progress", "pipe:1", "-nostats"])
                .args(&sw_args),
            cancel,
            feed,
            Some(&mut frames),
        )
        .map_err(|e| cancelled_or(e, tmp_path, "ffmpeg fallback failed"))?;
    }

    if !out.status.success() {
        let _ = fs::remove_file(tmp_path);
        let err = String::from_utf8_lossy(&out.stderr);
        let tail = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("ffmpeg export failed");
        return Err(tail.to_string());
    }
    on_progress(ExportProgress {
        stage: "finalizing".into(),
        ..fallback_progress(stage, total, total, started)
    });

    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)
}

/// Streams one frame-sized layer per output frame into a child's stdin.
type Feed<'a> = &'a (dyn Fn(&mut dyn std::io::Write) -> std::io::Result<()> + Sync);

/// The last `frame=` an ffmpeg `-progress` stream reported, or none yet.
fn read_progress_frames(pipe: impl std::io::Read, latest: &std::sync::atomic::AtomicU64) {
    use std::io::BufRead;
    use std::sync::atomic::Ordering;
    for line in std::io::BufReader::new(pipe).lines().map_while(Result::ok) {
        if let Some(n) = line
            .strip_prefix("frame=")
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            latest.store(n.saturating_add(1), Ordering::Relaxed);
        }
    }
}

fn run_cancellable(
    cmd: &mut Command,
    cancel: &std::sync::atomic::AtomicBool,
    feed: Option<Feed<'_>>,
    mut on_frames: Option<&mut dyn FnMut(u64)>,
) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicU64, Ordering};
    let mut child = cmd
        .stdin(if feed.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(if on_frames.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let latest = AtomicU64::new(0);
    let mut reported = 0u64;
    std::thread::scope(|scope| {
        if let Some(pipe) = stdout {
            let latest = &latest;
            scope.spawn(move || read_progress_frames(pipe, latest));
        }
        let reader = scope.spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut pipe) = stderr {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        });
        if let (Some(feed), Some(mut pipe)) = (feed, stdin) {
            // A closed pipe means ffmpeg stopped reading (done, failed or cancelled).
            scope.spawn(move || {
                let _ = feed(&mut pipe);
            });
        }
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Ok(std::process::Output {
                        status,
                        stdout: Vec::new(),
                        stderr: reader.join().unwrap_or_default(),
                    });
                }
                Ok(None) if cancel.load(Ordering::Relaxed) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(EXPORT_CANCELLED.into());
                }
                Ok(None) => {
                    let seen = latest.load(Ordering::Relaxed);
                    if seen > reported {
                        reported = seen;
                        if let Some(report) = on_frames.as_mut() {
                            report(seen.saturating_sub(1));
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
            }
        }
    })
}

/// Writes the cursor layer for every output frame of `assets.plan`.
fn feed_cursor_layer(assets: &ExportAssets, out: &mut dyn std::io::Write) -> std::io::Result<()> {
    let plan = &assets.plan;
    let mut layer = crate::cursor_paint::CursorLayer::new(
        assets.frame_w,
        assets.frame_h,
        [f64::from(assets.frame_x), f64::from(assets.frame_y)],
    );
    for n in 0..plan.total_frames() {
        let frame = plan.frame(n);
        layer.paint(plan.cursor_pose(&frame).as_ref(), n);
        out.write_all(&layer.pixels)?;
    }
    out.flush()
}

fn cancelled_or(err: String, tmp_path: &Path, context: &str) -> String {
    let _ = fs::remove_file(tmp_path);
    if err == EXPORT_CANCELLED {
        err
    } else {
        format!("{context}: {err}")
    }
}

fn publish_video_export(
    temp: &Path,
    output: &Path,
    size_limit: Option<f64>,
) -> Result<u64, String> {
    publish_video_export_as(temp, output, size_limit, crate::user_file::session_umask())
}

/// Moves a whole export from its hidden temp name (written under the bridge's private umask)
/// to `output`, readable as any file the person made under `umask`.
fn publish_video_export_as(
    temp: &Path,
    output: &Path,
    size_limit: Option<f64>,
    umask: u32,
) -> Result<u64, String> {
    let result = (|| {
        let size = fs::metadata(temp)
            .map_err(|e| format!("failed to read export size: {e}"))?
            .len();
        if size_limit.is_some_and(|limit| size as f64 >= limit) {
            return Err("export exceeds the requested size limit".into());
        }
        crate::user_file::share_with_user_as(temp, umask)
            .map_err(|e| format!("failed to publish export: {e}"))?;
        fs::rename(temp, output).map_err(|e| format!("failed to publish export: {e}"))?;
        Ok(size)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

fn unique_export_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let base = dir.join(format!("{stem}.{ext}"));
    if !base.exists() {
        return base;
    }
    for n in 2..1000u32 {
        let candidate = dir.join(format!("{stem}-{n}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.{ext}", Uuid::new_v4().simple()))
}

fn find_gpu_render_worker() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("reaper-render");
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{BackdropConfig, FrameStyle, SpeedRamp, VideoTrimRange, WebcamConfig};
    use crate::telemetry::{EasingStyle, ZoomKeyframe};

    #[test]
    fn the_fallback_reports_ffmpeg_frames_and_never_claims_done_early() {
        let latest = std::sync::atomic::AtomicU64::new(0);
        read_progress_frames(
            "frame=0\nfps=0.0\nprogress=continue\nframe=119\nout_time_us=1983333\nprogress=continue\n"
                .as_bytes(),
            &latest,
        );
        assert_eq!(latest.load(std::sync::atomic::Ordering::Relaxed), 120);
        let started = std::time::Instant::now();
        let half = fallback_progress("video", 120, 240, started);
        assert!((half.percent - 50.0).abs() < 1e-9);
        assert_eq!(half.stage, "video");
        let over = fallback_progress("video", 300, 240, started);
        assert!(
            over.percent <= 99.0,
            "100 % waits for the file to be published"
        );
        assert_eq!(fallback_progress("audio", 0, 0, started).percent, 0.0);
    }

    #[test]
    fn export_options_default_to_no_size_limit() -> serde_json::Result<()> {
        let opts: ExportOptions = serde_json::from_str(r#"{"preset":"share"}"#)?;
        assert_eq!(opts.max_size_mb, None);
        Ok(())
    }

    #[test]
    fn size_limit_rejects_an_oversized_file_before_replacing_existing_export() -> std::io::Result<()>
    {
        let dir = std::env::temp_dir().join(format!("reaper-size-limit-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        let temp = dir.join("pending.mp4");
        let output = dir.join("published.mp4");
        fs::write(&output, b"original")?;
        fs::write(&temp, [0; 10])?;
        assert!(publish_video_export(&temp, &output, Some(10.0)).is_err());
        assert_eq!(fs::read(&output)?, b"original");
        assert!(!temp.exists());
        fs::write(&temp, [0; 9])?;
        assert_eq!(publish_video_export(&temp, &output, Some(10.0)), Ok(9));
        assert_eq!(fs::metadata(&output)?.len(), 9);
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_published_export_is_readable_like_any_file_the_person_saves() -> std::io::Result<()> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("reaper-export-mode-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        let mode = |p: &Path| fs::metadata(p).map(|m| m.permissions().mode() & 0o777);
        for (umask, want) in [(0o022, 0o644), (0o002, 0o664), (0o077, 0o600)] {
            let temp = dir.join(format!(".reaper-{umask:o}.mp4"));
            let output = dir.join(format!("reaper-{umask:o}.mp4"));
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            fs::write(&temp, [0; 4])?;
            assert_eq!(mode(&temp)?, 0o600, "private while it is rendered");
            assert_eq!(publish_video_export_as(&temp, &output, None, umask), Ok(4));
            assert_eq!(mode(&output)?, want, "umask {umask:o}");
            assert!(!temp.exists());
        }
        fs::remove_dir_all(dir)
    }

    #[test]
    fn builds_wysiwyg_nvenc_args_with_zoom_gradient_mask_and_atempo() {
        let proj = VideoProject {
            id: "vid-1".into(),
            revision: 1,
            title: "Demo".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            video_path: "/tmp/in.mp4".into(),
            proxy_path: None,
            peaks_path: None,
            poster_path: None,
            webcam_path: None,
            webcam_offset_ms: None,
            preview_video: None,
            camera_parts: Vec::new(),
            camera_sync: None,
            telemetry_path: None,
            cursor_baked_in: false,
            audio_tracks: vec![],
            first_frame_mono_us: None,
            width: 1280,
            height: 720,
            fps: 60,
            duration_ms: 10_000,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle {
                padding: 48.0,
                radius: 18.0,
                ..FrameStyle::default()
            },
            trim: VideoTrimRange {
                start_ms: 1000,
                end_ms: 7000,
                cuts: vec![],
                speed: 2.5,
                speed_ramps: vec![],
            },
            zooms: vec![ZoomKeyframe {
                id: "z1".into(),
                start_ms: 2000,
                end_ms: 5000,
                target_x: 0.7,
                target_y: 0.3,
                scale: 1.8,
                easing: EasingStyle::Smooth,
                auto: false,
                instant: false,
            }],
            chapters: vec![],
            transition: "fade".into(),
            smooth_cursor: true,
            click_ripples: true,
            show_keystrokes: false,
            cursor_scale: 1.0,
            cursor_style: "default".into(),
            captions: vec![],
            show_captions: false,
            caption_style: crate::project::CaptionStyle::default(),
            webcam: WebcamConfig::default(),
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks: vec![],
            monitor_switches: vec![],
            monitor_transition_ms: 320,
            telemetry: None,
            format: None,
            watermark: None,
            min_reader: 0,
            annotations: Vec::new(),
            extra: serde_json::Map::new(),
        };
        let opts = ExportOptions {
            preset: ExportPreset::Sharp,
            fps: 60,
            max_height: Some(720),
            max_size_mb: None,
            output_name: Some("launch".into()),
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let assets = prepare_export_assets(&proj, &opts).unwrap();
        assert!(assets.backdrop_ppm.exists());
        assert!(assets.frame_mask_pgm.exists());
        let args =
            build_nvenc_export_args(&proj, &opts, Path::new("/tmp/launch.mp4"), &assets, true)
                .unwrap();
        let fc = args
            .iter()
            .skip_while(|a| *a != "-filter_complex")
            .nth(1)
            .unwrap();
        assert!(args.contains(&"hevc_nvenc".to_string()));
        assert!(fc.contains("alphamerge"));
        assert!(fc.contains("overlay=48:48"));
        let view = fs::read_to_string(assets.view_commands.as_ref().unwrap()).unwrap();
        assert!(
            fc.contains("sendcmd=f=") && fc.contains("crop@view="),
            "{fc}"
        );
        assert!(
            view.lines().any(|l| l.contains("crop@view w round(iw*0.")),
            "{view}"
        );
        assert!(fc.contains("atempo=2.0,atempo=1.2500"));

        let opts = ExportOptions {
            max_size_mb: Some(10.0),
            ..opts
        };
        for software in [true, false] {
            let args = build_export_args_with_encoder(
                &proj,
                &opts,
                Path::new("/tmp/launch.mp4"),
                &assets,
                false,
                Some(Path::new("/tmp/studio-audio.opus")),
                software,
            )
            .unwrap();
            assert!(args
                .windows(2)
                .any(|pair| pair == ["-i", "/tmp/studio-audio.opus"]));
            let fc = &args[args
                .iter()
                .position(|arg| arg == "-filter_complex")
                .unwrap()
                + 1];
            assert!(fc.contains("[3:a:0]apad"));
            assert!(!fc.contains("atempo="));
            assert!(args.iter().any(|arg| arg == "-maxrate"));
        }
    }

    #[test]
    fn authoritative_cuts_reject_empty_timeline_and_seek_single_survivor() {
        let mut proj = VideoProject {
            id: "vid-cut".into(),
            revision: 1,
            title: "Cut Test".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            video_path: "/tmp/in.mp4".into(),
            proxy_path: None,
            peaks_path: None,
            poster_path: None,
            webcam_path: None,
            webcam_offset_ms: None,
            preview_video: None,
            camera_parts: Vec::new(),
            camera_sync: None,
            telemetry_path: None,
            cursor_baked_in: false,
            audio_tracks: vec![],
            first_frame_mono_us: None,
            width: 640,
            height: 360,
            fps: 30,
            duration_ms: 3000,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle::default(),
            trim: VideoTrimRange {
                start_ms: 0,
                end_ms: 3000,
                cuts: vec![[0, 3000]],
                speed: 1.0,
                speed_ramps: vec![],
            },
            zooms: vec![],
            chapters: vec![],
            transition: "cut".into(),
            smooth_cursor: true,
            click_ripples: true,
            show_keystrokes: false,
            cursor_scale: 1.0,
            cursor_style: "default".into(),
            captions: vec![],
            show_captions: false,
            caption_style: crate::project::CaptionStyle::default(),
            webcam: WebcamConfig::default(),
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks: vec![],
            monitor_switches: vec![],
            monitor_transition_ms: 320,
            telemetry: None,
            format: None,
            watermark: None,
            min_reader: 0,
            annotations: Vec::new(),
            extra: serde_json::Map::new(),
        };
        let opts = ExportOptions {
            preset: ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let assets = prepare_export_assets(&proj, &opts).unwrap();
        assert!(
            build_nvenc_export_args(&proj, &opts, Path::new("/tmp/out.mp4"), &assets, false)
                .is_err()
        );

        proj.trim.cuts = vec![[0, 1000]];
        let args = build_nvenc_export_args(&proj, &opts, Path::new("/tmp/out.mp4"), &assets, false)
            .unwrap();
        let ss_val = args.iter().skip_while(|a| *a != "-ss").nth(1).unwrap();
        assert_eq!(ss_val, "0.500000");
        assert!(filter_complex(&args).contains("[1:v]setpts=PTS-0.500000/TB"));
        assert_eq!(map_source_s_to_output_s(2.5, &[(1.0, 3.0)], 1.0), Some(1.5));
    }

    #[test]
    fn builds_gif_palette_and_chains_atempo_safely() {
        assert_eq!(build_atempo_chain(3.0), "atempo=2.0,atempo=1.5000");
        assert_eq!(build_atempo_chain(0.5), "atempo=0.5000");
        assert_eq!(
            kept_segments(0, 10_000, &[[2000, 4000]]),
            vec![(0.0, 2.0), (4.0, 10.0)]
        );
    }

    #[test]
    fn end_to_end_ffmpeg_wysiwyg_filtergraph_renders_valid_mp4() {
        let tmp = std::env::temp_dir().join(format!("reaper-e2e-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let src_mp4 = tmp.join("in.mp4");
        let out_mp4 = tmp.join("out.mp4");
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&src_mp4)
            .status();
        assert!(
            gen.is_ok_and(|s| s.success()),
            "ffmpeg is required to run end-to-end export test (never silently skip)"
        );
        let proj = VideoProject {
            id: "vid-e2e".into(),
            revision: 1,
            title: "E2E".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            video_path: src_mp4.to_string_lossy().into_owned(),
            proxy_path: None,
            peaks_path: None,
            poster_path: None,
            webcam_path: None,
            webcam_offset_ms: None,
            preview_video: None,
            camera_parts: Vec::new(),
            camera_sync: None,
            telemetry_path: None,
            cursor_baked_in: false,
            audio_tracks: vec![],
            first_frame_mono_us: None,
            width: 320,
            height: 180,
            fps: 30,
            duration_ms: 1000,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle {
                padding: 24.0,
                radius: 14.0,
                shadow: 0.6,
                ..FrameStyle::default()
            },
            trim: VideoTrimRange {
                start_ms: 0,
                end_ms: 900,
                cuts: vec![],
                speed: 1.5,
                speed_ramps: vec![],
            },
            zooms: vec![ZoomKeyframe {
                id: "z1".into(),
                start_ms: 150,
                end_ms: 750,
                target_x: 0.65,
                target_y: 0.4,
                scale: 1.6,
                easing: EasingStyle::Smooth,
                auto: false,
                instant: false,
            }],
            chapters: vec![],
            transition: "fade".into(),
            smooth_cursor: true,
            click_ripples: true,
            show_keystrokes: false,
            cursor_scale: 1.0,
            cursor_style: "default".into(),
            captions: vec![],
            show_captions: false,
            caption_style: crate::project::CaptionStyle::default(),
            webcam: WebcamConfig::default(),
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks: vec![],
            monitor_switches: vec![],
            monitor_transition_ms: 320,
            telemetry: None,
            format: None,
            watermark: None,
            min_reader: 0,
            annotations: Vec::new(),
            extra: serde_json::Map::new(),
        };
        let opts = ExportOptions {
            preset: ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let assets = prepare_export_assets(&proj, &opts).unwrap();
        let args = build_nvenc_export_args(&proj, &opts, &out_mp4, &assets, true).unwrap();
        let mut run = Command::new("ffmpeg").args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
        let no_nvenc = [
            "Cannot load libcuda",
            "No capable devices found",
            "Error while opening encoder",
        ]
        .iter()
        .any(|sign| stderr.contains(sign));
        if !run.status.success() && no_nvenc {
            let _ = fs::remove_file(&out_mp4);
            let sw_args =
                build_export_args_with_encoder(&proj, &opts, &out_mp4, &assets, true, None, true)
                    .unwrap();
            assert!(sw_args.iter().any(|a| a == "libx264"));
            run = Command::new("ffmpeg").args(&sw_args).output().unwrap();
        }
        assert!(
            run.status.success(),
            "ffmpeg wysiwyg export failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let meta = fs::metadata(&out_mp4).unwrap();
        assert!(meta.len() > 1000, "exported mp4 was unexpectedly tiny");
        let _ = fs::remove_dir_all(&tmp);
    }

    fn fixture_project(video_path: &str) -> VideoProject {
        VideoProject {
            id: "vid-fixture".into(),
            revision: 1,
            title: "Fixture".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            video_path: video_path.into(),
            proxy_path: None,
            peaks_path: None,
            poster_path: None,
            webcam_path: None,
            webcam_offset_ms: None,
            preview_video: None,
            camera_parts: Vec::new(),
            camera_sync: None,
            telemetry_path: None,
            cursor_baked_in: false,
            audio_tracks: vec![],
            first_frame_mono_us: None,
            width: 320,
            height: 180,
            fps: 30,
            duration_ms: 3000,
            backdrop: BackdropConfig::default(),
            frame: FrameStyle {
                padding: 24.0,
                radius: 14.0,
                shadow: 0.6,
                ..FrameStyle::default()
            },
            trim: VideoTrimRange {
                start_ms: 0,
                end_ms: 3000,
                cuts: vec![],
                speed: 1.0,
                speed_ramps: vec![],
            },
            zooms: vec![],
            chapters: vec![],
            transition: "cut".into(),
            smooth_cursor: true,
            click_ripples: true,
            show_keystrokes: false,
            cursor_scale: 1.0,
            cursor_style: "default".into(),
            captions: vec![],
            show_captions: false,
            caption_style: CaptionStyle::default(),
            webcam: WebcamConfig::default(),
            audio_mix: reaper_audio::AudioMixConfig::default(),
            preview_audio_path: None,
            monitor_tracks: vec![],
            monitor_switches: vec![],
            monitor_transition_ms: 320,
            telemetry: None,
            format: None,
            watermark: None,
            min_reader: 0,
            annotations: Vec::new(),
            extra: serde_json::Map::new(),
        }
    }

    fn filter_complex(args: &[String]) -> &str {
        args.iter()
            .skip_while(|a| *a != "-filter_complex")
            .nth(1)
            .map_or("", String::as_str)
    }

    #[test]
    fn filter_values_escape_both_ffmpeg_parser_levels() {
        assert_eq!(ffmpeg_filter_value("/tmp/plain.srt"), "/tmp/plain.srt");
        assert_eq!(ffmpeg_filter_value("/t/a:b"), "/t/a\\\\:b");
        assert_eq!(ffmpeg_filter_value("/t/it's"), "/t/it\\\\\\'s");
        assert_eq!(ffmpeg_filter_value("/t/[x],y;z"), "/t/\\[x\\]\\,y\\;z");
        assert_eq!(ffmpeg_filter_value("a\\b"), "a\\\\\\\\b");
    }

    #[test]
    fn ramped_cut_exports_keep_audio_and_zooms_on_the_output_clock() {
        let mut proj = fixture_project("/tmp/in.mp4");
        proj.trim = VideoTrimRange {
            start_ms: 0,
            end_ms: 10_000,
            cuts: vec![[1_000, 2_000]],
            speed: 1.0,
            speed_ramps: vec![SpeedRamp {
                id: "r".into(),
                start_ms: 4_000,
                end_ms: 8_000,
                speed: 8.0,
            }],
        };
        proj.zooms = vec![ZoomKeyframe {
            id: "z".into(),
            start_ms: 4_000,
            end_ms: 8_000,
            target_x: 0.5,
            target_y: 0.5,
            scale: 1.5,
            easing: EasingStyle::Smooth,
            auto: false,
            instant: false,
        }];
        let opts = ExportOptions {
            preset: ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let assets = prepare_export_assets(&proj, &opts).unwrap();
        let args = build_export_args_with_encoder(
            &proj,
            &opts,
            Path::new("/tmp/out.mp4"),
            &assets,
            true,
            None,
            true,
        )
        .unwrap();
        let fc = filter_complex(&args);
        assert!(fc.contains("atrim=start=4.000:end=8.000,asetpts=PTS-STARTPTS,atempo=2.0,atempo=2.0,atempo=2.0000[as"));
        assert!(fc.contains("concat=n=4:v=0:a=1[aout]"));
        assert!(!fc.contains("[acut]"));
        // The zoom covers source 4-8 s, which the cut and the 8x ramp put at 3.0-3.5 s.
        let view = fs::read_to_string(assets.view_commands.as_ref().unwrap()).unwrap();
        let zoomed: Vec<f64> = view
            .lines()
            .filter(|l| !l.contains("w round(iw*1.0000000)"))
            .map(|l| l.split(' ').next().unwrap().parse().unwrap())
            .collect();
        assert!(!zoomed.is_empty(), "{view}");
        assert!(
            zoomed.iter().all(|t| (2.99..3.51).contains(t)),
            "zoom commands outside 3.0-3.5 s: {zoomed:?}"
        );
        assert_eq!(
            args.iter()
                .skip_while(|a| *a != "-t")
                .nth(1)
                .map(String::as_str),
            Some("5.500")
        );
        assert_eq!(build_atempo_chain(0.25), "atempo=0.5,atempo=0.5000");
    }

    #[test]
    fn image_backdrops_keep_the_frame_shadow_and_refuse_protocol_paths() {
        let tmp = std::env::temp_dir().join(format!("reaper-imgbd-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let png = tmp.join("wall.png");
        let made = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=0xF04040:s=64x64",
                "-frames:v",
                "1",
            ])
            .arg(&png)
            .status();
        assert!(made.is_ok_and(|s| s.success()), "ffmpeg is required");
        let mut proj = fixture_project("/tmp/in.mp4");
        proj.backdrop.kind = "image".into();
        proj.backdrop.image_path = Some(png.to_string_lossy().into_owned());
        let opts = ExportOptions {
            preset: ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let assets = prepare_export_assets(&proj, &opts).unwrap();
        let rgb = read_ppm_rgb(&assets.backdrop_ppm, assets.out_w, assets.out_h).unwrap();
        let at = |x: u32, y: u32| {
            let i = (y as usize * assets.out_w as usize + x as usize) * 3;
            [rgb[i], rgb[i + 1], rgb[i + 2]]
        };
        let corner = at(1, 1);
        let under_frame = at(assets.out_w / 2, assets.out_h / 2);
        assert!(
            corner[0] > 200 && corner[1] < 100,
            "image backdrop missing: {corner:?}"
        );
        assert!(
            under_frame[0] < corner[0],
            "frame shadow missing over image"
        );

        proj.backdrop.image_path = Some("concat:/etc/passwd".into());
        let fallback = prepare_export_assets(&proj, &opts).unwrap();
        assert!(read_ppm_rgb(&fallback.backdrop_ppm, fallback.out_w, fallback.out_h).is_some());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn burned_captions_survive_hostile_temp_paths_ramps_and_cuts() {
        if !ffmpeg_has_filter("subtitles") {
            eprintln!("ffmpeg built without libass; burned captions are skipped by design");
            return;
        }
        let tmp = std::env::temp_dir().join(format!("reaper-cap-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&tmp).unwrap();
        let src = tmp.join("in.mp4");
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30:duration=3",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=3",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
            ])
            .arg(&src)
            .status();
        assert!(gen.is_ok_and(|s| s.success()), "ffmpeg is required");
        let mut proj = fixture_project(&src.to_string_lossy());
        proj.transition = "fade".into();
        proj.trim.cuts = vec![[800, 1_200]];
        proj.trim.speed_ramps = vec![SpeedRamp {
            id: "r".into(),
            start_ms: 1_500,
            end_ms: 2_500,
            speed: 2.0,
        }];
        proj.show_captions = true;
        proj.caption_style.position = "top".into();
        proj.captions = vec![crate::project::CaptionCue {
            id: "c".into(),
            start_ms: 100,
            end_ms: 2_800,
            text: "it's [fine], really; 10:30".into(),
            words: vec![],
        }];
        let opts = ExportOptions {
            preset: ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: None,
        };
        let mut assets = prepare_export_assets(&proj, &opts).unwrap();
        let hostile = tmp.join("it's, [odd]; dir:x");
        fs::create_dir_all(&hostile).unwrap();
        let moved = hostile.join("captions.srt");
        fs::copy(assets.captions_srt.as_ref().unwrap(), &moved).unwrap();
        assets.captions_srt = Some(moved);
        let out = tmp.join("out.mp4");
        let args =
            build_export_args_with_encoder(&proj, &opts, &out, &assets, true, None, true).unwrap();
        assert!(filter_complex(&args).contains("force_style="));
        let run = Command::new("ffmpeg").args(&args).output().unwrap();
        assert!(
            run.status.success(),
            "captioned export failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_type,duration",
                "-of",
                "csv=p=0",
            ])
            .arg(&out)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&probe.stdout);
        let durations: Vec<f64> = text
            .lines()
            .filter_map(|l| l.split(',').nth(1)?.parse().ok())
            .collect();
        assert_eq!(durations.len(), 2, "{text}");
        for d in &durations {
            assert!((d - 2.1).abs() < 0.12, "stream duration drifted: {text}");
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cut_fades_and_dissolves_reach_the_fallback_filtergraph() {
        let edl = reaper_audio::EditDecisionList::build(0, 3000, &[[1000, 1500]], 1.0);
        assert!(cut_transition_windows(&edl, "cut").is_empty());
        assert!(cut_transition_windows(&edl, "zoom-punch").is_empty());
        let fade = cut_transition_windows(&edl, "fade");
        assert_eq!(fade.len(), 1);
        let (a, cut, b) = fade[0];
        assert!((cut - 1.0).abs() < 1e-9);
        assert!((cut - a - 0.16).abs() < 1e-9 && (b - cut - 0.16).abs() < 1e-9);
        let short = reaper_audio::EditDecisionList::build(0, 3000, &[[200, 2900]], 1.0);
        let (a, cut, b) = cut_transition_windows(&short, "dissolve")[0];
        assert!(
            (cut - a - 0.07).abs() < 1e-9,
            "a short side shortens its half"
        );
        assert!((b - cut - 0.035).abs() < 1e-9);

        let mut proj = fixture_project("/tmp/in.mp4");
        proj.trim.cuts = vec![[1000, 1500]];
        let opts = ExportOptions {
            preset: ExportPreset::Share,
            fps: 30,
            max_height: None,
            max_size_mb: None,
            output_name: None,
            canvas_height: None,
            video_bitrate: None,
            watermark: Some(false),
        };
        let assets = prepare_export_assets(&proj, &opts).unwrap();
        let graph = |transition: &str, proj: &mut VideoProject| {
            proj.transition = transition.into();
            let args = build_export_args_with_encoder(
                proj,
                &opts,
                Path::new("/tmp/out.mp4"),
                &assets,
                false,
                None,
                true,
            )
            .unwrap();
            filter_complex(&args).to_string()
        };
        let plain = graph("cut", &mut proj);
        assert!(!plain.contains("cutl0"), "{plain}");
        let fade = graph("fade", &mut proj);
        assert!(fade.contains("color=c=black"), "{fade}");
        assert!(fade.contains("colorchannelmixer=aa=0.96[cutl0]"), "{fade}");
        assert!(fade.contains("enable='between(t,0.840,1.160)'"), "{fade}");
        let dissolve = graph("dissolve", &mut proj);
        assert!(dissolve.contains("split=2[bg][bgx0]"), "{dissolve}");
        assert!(
            dissolve.contains("[bgx0]format=rgba,fade=t=in"),
            "{dissolve}"
        );
    }

    #[test]
    fn fallback_captions_follow_the_layout_safe_area_and_mark() {
        let style = |position: &str| CaptionStyle {
            position: position.into(),
            ..CaptionStyle::default()
        };
        let field = |s: &str, key: &str| -> f64 {
            s.split(',')
                .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
                .and_then(|v| v.parse().ok())
                .expect("force_style carries the field")
        };
        let full = Rect {
            x: 0.0,
            y: 0.0,
            w: 1080.0,
            h: 1920.0,
        };
        let safe = Rect {
            x: 59.0,
            y: 211.0,
            w: 891.0,
            h: 1325.0,
        };
        let mark = Rect {
            x: 706.0,
            y: 1447.0,
            w: 220.0,
            h: 65.0,
        };
        let at = |safe: Option<Rect>, mark: Option<Rect>| CaptionPlacement {
            out_w: 1080,
            out_h: 1920,
            frame: full,
            safe,
            mark,
        };
        let play_px = 1920.0 / 288.0;
        let free = subtitle_force_style(&style("bottom"), &at(None, None));
        let held = subtitle_force_style(&style("bottom"), &at(Some(safe), None));
        let lifted = subtitle_force_style(&style("bottom"), &at(Some(safe), Some(mark)));
        assert!(field(&held, "MarginV") > field(&free, "MarginV"));
        assert!(
            1920.0 - field(&held, "MarginV") * play_px <= safe.bottom(),
            "{held}"
        );
        assert!(
            1920.0 - field(&lifted, "MarginV") * play_px < mark.y,
            "{lifted}"
        );
        assert!(field(&lifted, "MarginL") * 1080.0 / 384.0 >= safe.x - 3.0);

        let top = subtitle_force_style(&style("top"), &at(Some(safe), Some(mark)));
        assert!(top.contains("Alignment=8"), "{top}");
        assert!(field(&top, "MarginV") * play_px >= safe.y, "{top}");
        let top_free = subtitle_force_style(&style("top"), &at(None, None));
        assert!(field(&top_free, "MarginV") < field(&top, "MarginV"));
    }

    fn fake_worker(dir: &Path, name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn a_worker_without_a_gpu_hands_over_and_other_failures_do_not() {
        let dir = std::env::temp_dir().join(format!("reaper-route-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let proj = fixture_project("/tmp/in.mp4");
        let opts: ExportOptions = serde_json::from_str(r#"{"preset":"share"}"#).unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let out = dir.join("out.mp4");
        let run = |worker: &Path| run_gpu_worker(worker, &proj, &opts, &out, &cancel, &mut |_| {});
        let no_gpu = fake_worker(
            &dir,
            "no-gpu",
            &format!(
                "echo 'Error: no usable GPU: no Vulkan adapter' >&2; exit {GPU_UNAVAILABLE_EXIT}"
            ),
        );
        let handed_over = matches!(
            run(&no_gpu),
            Ok(WorkerOutcome::Unavailable(reason)) if reason.contains("no Vulkan adapter")
        );
        assert!(handed_over, "a missing GPU should hand the export over");
        let broken = fake_worker(
            &dir,
            "broken",
            "echo 'Error: source is unreadable' >&2; exit 1",
        );
        assert_eq!(
            run(&broken).err(),
            Some(ExportFailure::Failed(
                "reaper-render failed: Error: source is unreadable".into()
            ))
        );
        let good = fake_worker(&dir, "good", "echo done > \"$2\"");
        assert!(matches!(run(&good), Ok(WorkerOutcome::Rendered)));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_fallback_names_what_it_leaves_out() {
        let mut proj = fixture_project("/tmp/in.mp4");
        assert!(fallback_gaps(&proj, None).is_empty());
        proj.frame.tilt = 0.4;
        proj.backdrop.halftone = true;
        let gaps = fallback_gaps(&proj, None);
        let ids: Vec<&str> = gaps.iter().map(|g| g.id).collect();
        assert_eq!(ids, ["tilt", "halftone"]);
        let failure = ExportFailure::NeedsConsent {
            gpu_error: None,
            gaps,
        };
        assert_eq!(
            failure.message(),
            "Exporting without the GPU would leave out: 3D tilt, Halftone backdrop"
        );
    }

    #[test]
    fn sweep_stale_temp_files_removes_only_matching_stale_entries() {
        let tmp = std::env::temp_dir().join(format!("reaper-sweep-test-{}", Uuid::new_v4()));
        let _ = fs::create_dir_all(&tmp);
        let stale_job = tmp.join("reaper-job-old.json");
        let stale_dir = tmp.join("reaper-gif-frames-old");
        let unrelated = tmp.join("keep-me.txt");
        let _ = fs::write(&stale_job, "{}");
        let _ = fs::create_dir_all(&stale_dir);
        let _ = fs::write(stale_dir.join("frames.nut"), "x");
        let _ = fs::write(&unrelated, "keep");

        assert_eq!(
            sweep_stale_temp_files(&tmp, std::time::Duration::from_secs(3600)),
            0
        );
        assert!(stale_job.exists() && stale_dir.exists() && unrelated.exists());

        assert_eq!(sweep_stale_temp_files(&tmp, std::time::Duration::ZERO), 2);
        assert!(!stale_job.exists() && !stale_dir.exists());
        assert!(unrelated.exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
