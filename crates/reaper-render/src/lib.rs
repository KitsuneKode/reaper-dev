use ab_glyph::{point, Font, FontRef, InvalidFont, ScaleFont, VariableFont};
use anyhow::{anyhow, ensure, Context, Result};
use bytemuck::{Pod, Zeroable};
use reaper_core::{
    format,
    project::{CaptionCue, CaptionStyle, WebcamConfig},
    telemetry::KeystrokeEvent,
};
use reaper_scene::critically_damped_progress;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::{mpsc, OnceLock};

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct CompositorUniforms {
    pub out_size: [f32; 2],
    pub _pad0: [f32; 2],
    pub frame_rect: [f32; 4],
    pub cam_params: [f32; 4],
    pub vel_params: [f32; 4],
    pub cursor_params: [f32; 4],
    pub cursor_fx: [f32; 4],
    pub cursor_vel: [f32; 4],
    pub backdrop_params: [f32; 4],
    pub shadow_params: [f32; 4],
    pub color_a: [f32; 4],
    pub color_b: [f32; 4],
    pub color_c: [f32; 4],
    pub webcam_rect: [f32; 4],
    pub webcam_flags: [f32; 4],
    pub webcam_crop: [f32; 4],
    pub webcam_fx: [f32; 4],
    pub hud_rect: [f32; 4],
    pub caption_rect: [f32; 4],
    pub hud_alpha: f32,
    pub scene_alpha: f32,
    pub browser_bar_height: f32,
    pub caption_alpha: f32,
    pub view_rect: [f32; 4],
    pub wm_rect: [f32; 4],
    pub wm_params: [f32; 4],
    pub film_params: [f32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputBitDepth {
    #[default]
    Eight,
    Ten,
}

impl OutputBitDepth {
    /// Bytes per pixel written by `read_frame_rgba` (`rgba` = 4, `rgba64le` = 8).
    pub fn output_bytes_per_pixel(self) -> u32 {
        match self {
            Self::Eight => 4,
            Self::Ten => 8,
        }
    }

    fn texture_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Eight => wgpu::TextureFormat::Rgba8Unorm,
            Self::Ten => wgpu::TextureFormat::Rgb10a2Unorm,
        }
    }
}

#[inline]
fn expand_10bit_to_16bit(v: u32) -> u16 {
    let v = v & 0x3ff;
    ((v << 6) | (v >> 4)) as u16
}

/// How the area around the frame is painted, as `paintBackdrop` in `src/editor/composite.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackdropKind {
    #[default]
    Gradient,
    Solid,
    Transparent,
    Image,
}

impl BackdropKind {
    /// `"solid"`, `"transparent"`, and `"image"` are their own kinds; `"gradient"`, `"mesh"` and
    /// anything else paint the three-stop gradient, as the preview does.
    pub fn parse(kind: &str) -> Self {
        match kind {
            "solid" => Self::Solid,
            "transparent" => Self::Transparent,
            "image" => Self::Image,
            _ => Self::Gradient,
        }
    }

    fn uniform(self) -> f32 {
        match self {
            Self::Gradient => 0.0,
            Self::Solid => 1.0,
            Self::Transparent => 2.0,
            Self::Image => 3.0,
        }
    }
}

/// Camera motion across one output frame, from a per-source-second velocity.
/// At `speed` 2 an output frame covers twice the source time, so the streak doubles.
pub fn per_output_frame(per_source_second: f64, speed: f64, fps: u32) -> f32 {
    (per_source_second * speed / f64::from(fps.max(1))) as f32
}

#[derive(Debug, Clone)]
pub struct FrameRenderParams<'a> {
    pub padding: f32,
    pub content_size: Option<[f32; 2]>,
    pub browser_bar: bool,
    pub radius: f32,
    /// Frame shadow strength (0 is none): opacity `0.18 + 0.5 s`, blur `64 s` px, drop `22 s` px.
    pub shadow: f32,
    pub frame_tilt: f32,
    pub frame_pitch_deg: f32,
    pub frame_yaw_deg: f32,
    pub frame_roll_deg: f32,
    pub frame_dof: f32,
    pub frame_grain: f32,
    pub frame_vignette: f32,
    pub webcam_cutout: bool,
    pub backdrop_kind: BackdropKind,
    pub backdrop_image: Option<RgbaFrame<'a>>,
    pub backdrop_blur: f32,
    pub halftone: bool,
    pub grad_angle_deg: f32,
    pub color_a: [f32; 3],
    pub color_b: [f32; 3],
    pub color_c: [f32; 3],
    pub scale: f32,
    pub center_x: f32,
    pub center_y: f32,
    /// Camera centre and scale change over one output frame (see [`per_output_frame`]).
    pub vel_x_uv: f32,
    pub vel_y_uv: f32,
    pub vel_scale: f32,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub cursor_vel_x_uv: f32,
    pub cursor_vel_y_uv: f32,
    pub cursor_shape: u8,
    pub cursor_scale: f32,
    pub cursor_click_scale: f32,
    pub cursor_opacity: f32,
    pub draw_cursor: bool,
    pub ripple_progress: Option<f32>,
    pub frame_index: u32,
    pub scene_alpha: f32,
    pub dip_black: f32,
    pub source_t_ms: f64,
    pub webcam: Option<WebcamFrame<'a>>,
    pub hud: Option<ActiveKeystroke<'a>>,
    pub caption: Option<ActiveCaption<'a>>,
    pub caption_style: Option<&'a CaptionStyle>,
    /// Crop of the recording the frame shows, `[left, top, width, height]` in 0..1; the
    /// camera, cursor and velocities above are relative to this crop.
    pub view_rect: [f32; 4],
    /// Output pixels per preview pixel, for the frame shadow's blur and drop.
    pub pixel_scale: f32,
    /// Short-form safe area `[x, y, w, h]` captions, the HUD and the bubble stay inside.
    pub safe_rect: Option<[f32; 4]>,
    /// Camera panel above the screen when the webcam is stacked.
    pub webcam_panel: Option<[f32; 4]>,
    /// Top-left of the screen frame (below any browser bar); centred when `None`.
    pub frame_origin: Option<[f32; 2]>,
}

pub const FULL_VIEW: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

pub const BROWSER_BAR_RATIO: f32 = 0.026;

pub fn browser_bar_height(width: f32) -> f32 {
    (width * BROWSER_BAR_RATIO).round()
}

#[derive(Debug, Clone, Copy)]
pub struct RgbaFrame<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct WebcamFrame<'a> {
    pub image: RgbaFrame<'a>,
    pub config: &'a WebcamConfig,
}

#[derive(Debug, Clone, Copy)]
pub struct WebcamLayout {
    pub rect: [f32; 4],
    pub radius: f32,
    pub opacity: f32,
}

pub fn webcam_layout_at(
    config: &WebcamConfig,
    source_t_ms: f64,
    width: f32,
    height: f32,
    zoom: f32,
) -> WebcamLayout {
    webcam_layout_in(
        config,
        source_t_ms,
        width,
        height,
        zoom,
        None,
        None,
        0.0,
        1.0,
    )
}

/// Where the camera sits: a bubble inside `safe` (the whole canvas when `None`), or the
/// stacked `panel` with `panel_radius` corners, then blended toward any keyframed mode.
/// `pixel_scale` is output pixels per preview pixel, which sizes the bubble's edge margin.
#[allow(clippy::too_many_arguments)]
pub fn webcam_layout_in(
    config: &WebcamConfig,
    source_t_ms: f64,
    width: f32,
    height: f32,
    zoom: f32,
    safe: Option<[f32; 4]>,
    panel: Option<[f32; 4]>,
    panel_radius: f32,
    pixel_scale: f32,
) -> WebcamLayout {
    let (base_rect, base_radius) = if let Some(panel) = panel {
        let radius = panel_radius.max(0.0).min(panel[2].min(panel[3]) / 2.0);
        (panel, radius)
    } else {
        let shrink = if config.auto_shrink_on_zoom && zoom > 1.02 {
            1.0 - 0.32 * ((zoom - 1.0) / 0.85).min(1.0)
        } else {
            1.0
        };
        let [bx, by, bw, bh] = safe.unwrap_or([0.0, 0.0, width, height]);
        let r = format::bubble_rect(
            f64::from(width),
            f64::from(height),
            format::Rect {
                x: f64::from(bx),
                y: f64::from(by),
                w: f64::from(bw),
                h: f64::from(bh),
            },
            config,
            f64::from(shrink),
            f64::from(pixel_scale),
        );
        let radius_frac = match config.shape.as_str() {
            "circle" => 0.5,
            "squircle" => 0.28,
            _ => 0.14,
        };
        let size = r.w as f32;
        ([r.x as f32, r.y as f32, size, size], size * radius_frac)
    };

    let mut best: Option<(&str, f32)> = None;
    for kf in &config.keyframes {
        let s = kf.start_ms as f64;
        let e = kf.end_ms as f64;
        if source_t_ms < s || source_t_ms > e || e <= s {
            continue;
        }
        let dur = (e - s).max(160.0);
        let ramp = 480.0f64.min(dur * 0.30);
        let w = if source_t_ms < s + ramp {
            critically_damped_progress((source_t_ms - s) / ramp, 8.0)
        } else if source_t_ms > e - ramp {
            critically_damped_progress((e - source_t_ms) / ramp, 8.0)
        } else {
            1.0
        } as f32;
        if best.is_none_or(|(_, bw)| w > bw) {
            best = Some((kf.mode.as_str(), w));
        }
    }

    let Some((mode, w)) = best else {
        return WebcamLayout {
            rect: base_rect,
            radius: base_radius,
            opacity: 1.0,
        };
    };

    let lerp = |a: f32, b: f32| a + (b - a) * w;
    let margin = (width.min(height) * 0.035).clamp(12.0, 36.0);
    match mode {
        "fullscreen" => {
            let target = [
                margin,
                margin,
                (width - margin * 2.0).max(2.0),
                (height - margin * 2.0).max(2.0),
            ];
            WebcamLayout {
                rect: [
                    lerp(base_rect[0], target[0]),
                    lerp(base_rect[1], target[1]),
                    lerp(base_rect[2], target[2]),
                    lerp(base_rect[3], target[3]),
                ],
                radius: lerp(base_radius, 20.0),
                opacity: 1.0,
            }
        }
        "split" => {
            let panel_w = (width * 0.38 - margin).max(2.0);
            let target = [
                width - panel_w - margin,
                margin,
                panel_w,
                (height - margin * 2.0).max(2.0),
            ];
            WebcamLayout {
                rect: [
                    lerp(base_rect[0], target[0]),
                    lerp(base_rect[1], target[1]),
                    lerp(base_rect[2], target[2]),
                    lerp(base_rect[3], target[3]),
                ],
                radius: lerp(base_radius, 18.0),
                opacity: 1.0,
            }
        }
        "hidden" => WebcamLayout {
            rect: base_rect,
            radius: base_radius,
            opacity: (1.0 - w).clamp(0.0, 1.0),
        },
        _ => WebcamLayout {
            rect: base_rect,
            radius: base_radius,
            opacity: 1.0,
        },
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ActiveCaption<'a> {
    pub cue: &'a CaptionCue,
    pub active_word: Option<usize>,
    pub alpha: f32,
}

pub fn active_caption(cues: &[CaptionCue], source_ms: f64) -> Option<ActiveCaption<'_>> {
    let cue = cues.iter().find(|c| {
        !c.text.trim().is_empty() && source_ms >= c.start_ms as f64 && source_ms <= c.end_ms as f64
    })?;
    let fade_in = ((source_ms - cue.start_ms as f64) / 90.0).clamp(0.0, 1.0);
    let fade_out = ((cue.end_ms as f64 - source_ms) / 90.0).clamp(0.0, 1.0);
    let fade = fade_in.min(fade_out);
    let active_word = cue
        .words
        .iter()
        .position(|w| source_ms >= w.start_ms as f64 && source_ms <= w.end_ms as f64);
    Some(ActiveCaption {
        cue,
        active_word,
        alpha: (fade * fade * (3.0 - 2.0 * fade)) as f32,
    })
}

#[derive(Debug, Clone, Copy)]
pub struct ActiveKeystroke<'a> {
    pub label: &'a str,
    pub alpha: f32,
}

pub fn active_keystroke(events: &[KeystrokeEvent], source_ms: f64) -> Option<ActiveKeystroke<'_>> {
    // Capture stores events in source-time order, including simultaneous keys.
    let end = events.partition_point(|e| e.t_ms as f64 <= source_ms);
    let event = events[..end].last()?;
    let age = source_ms - event.t_ms as f64;
    if !(0.0..1400.0).contains(&age) || event.label.is_empty() {
        return None;
    }
    let fade = (age / 140.0).min((1400.0 - age) / 240.0).clamp(0.0, 1.0);
    Some(ActiveKeystroke {
        label: &event.label,
        alpha: (fade * fade * (3.0 - 2.0 * fade)) as f32,
    })
}

pub fn parse_hex_rgb(hex: &str) -> [f32; 3] {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 {
        return [0.1, 0.1, 0.12];
    }
    let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(24) as f32 / 255.0;
    let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(24) as f32 / 255.0;
    let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(28) as f32 / 255.0;
    [r, g, b]
}

/// Keeps a bottom-centred overlay inside the safe area: no lower than `room` plus a margin
/// above its bottom edge, and within its sides.
fn place_in_safe(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    safe: Option<[f32; 4]>,
    room: f32,
    unit: f32,
) -> (f32, f32) {
    let Some([sx, sy, sw, sh]) = safe else {
        return (x, y);
    };
    let y = y
        .min(sy + sh - h - 12.0 * unit - room)
        .max(sy + 12.0 * unit);
    let x = x.max(sx).min((sx + sw - w).max(sx));
    (x, y)
}

fn rasterize_pill(label: &str, font_px: u32, max_width: u32) -> Result<(u32, u32, Vec<u8>)> {
    const GEIST: &[u8] = include_bytes!("../../../assets/fonts/Geist.ttf");
    static FONT: OnceLock<Result<FontRef<'static>, InvalidFont>> = OnceLock::new();
    let font = FONT
        .get_or_init(|| {
            let mut font = FontRef::try_from_slice(GEIST)?;
            font.set_variation(b"wght", 600.0);
            Ok(font)
        })
        .as_ref()
        .map_err(|e| anyhow!("loading Geist HUD font: {e}"))?;
    let size = font_px.max(1) as f32;
    let max_width = max_width.max(1);
    let scale =
        font.as_scaled(size * font.height_unscaled() / font.units_per_em().unwrap_or(1000.0));
    let padding = size * 1.6;
    let text_limit = max_width as f32 - padding;
    let mut glyphs = Vec::new();
    let mut advance = 0.0;
    let mut previous = None;
    for ch in label.chars().take(max_width as usize) {
        let id = scale.glyph_id(ch);
        let x = advance + previous.map_or(0.0, |prev| scale.kern(prev, id));
        let end = x + scale.h_advance(id);
        if end > text_limit && !glyphs.is_empty() {
            break;
        }
        glyphs.push((id, x));
        advance = end;
        previous = Some(id);
    }
    let width = ((advance + padding).ceil() as u32).clamp(1, max_width);
    let height = 2 * font_px.max(1);
    let cx = width as f32 / 2.0;
    let cy = height as f32 / 2.0;
    let radius = cx.min(cy);
    let mut pixels = vec![0; width as usize * height as usize * 4];
    // The shader expects premultiplied RGBA for correct filtering around the pill.
    for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (i % width as usize) as f32 + 0.5;
        let y = (i / width as usize) as f32 + 0.5;
        let dx = ((x - cx).abs() - (cx - radius)).max(0.0);
        let dy = ((y - cy).abs() - (cy - radius)).max(0.0);
        let dist = dx.hypot(dy) - radius;
        let coverage = (0.5 - dist).clamp(0.0, 1.0);
        let fill = coverage * 0.88;
        let border = (coverage - (-0.5 - dist).clamp(0.0, 1.0)) * 0.14;
        for (dst, channel) in pixel.iter_mut().zip([10.0, 11.0, 14.0, 255.0]) {
            *dst = (channel * fill * (1.0 - border) + 255.0 * border).round() as u8;
        }
    }

    let left = (width as f32 - advance) / 2.0;
    let baseline = cy + 1.0 + (scale.ascent() + scale.descent()) / 2.0;
    for (id, x) in glyphs {
        let glyph = id.with_scale_and_position(scale.scale(), point(left + x, baseline));
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let bounds = outline.px_bounds();
        outline.draw(|x, y, coverage| {
            let x = bounds.min.x as i32 + x as i32;
            let y = bounds.min.y as i32 + y as i32;
            if (0..width as i32).contains(&x) && (0..height as i32).contains(&y) {
                let offset = (y as usize * width as usize + x as usize) * 4;
                let alpha = coverage.clamp(0.0, 1.0);
                for (dst, channel) in pixels[offset..offset + 4]
                    .iter_mut()
                    .zip([250.0, 250.0, 250.0, 255.0])
                {
                    *dst = (f32::from(*dst) * (1.0 - alpha) + channel * alpha).round() as u8;
                }
            }
        });
    }
    Ok((width, height, pixels))
}

fn rasterize_caption_pill(
    cue: &CaptionCue,
    active_word: Option<usize>,
    font_px: u32,
    max_width: u32,
    preset: &str,
) -> Result<(u32, u32, Vec<u8>)> {
    const GEIST: &[u8] = include_bytes!("../../../assets/fonts/Geist.ttf");
    static CAP_FONT: OnceLock<Result<FontRef<'static>, InvalidFont>> = OnceLock::new();
    let font = CAP_FONT
        .get_or_init(|| {
            let mut font = FontRef::try_from_slice(GEIST)?;
            font.set_variation(b"wght", 650.0);
            Ok(font)
        })
        .as_ref()
        .map_err(|e| anyhow!("loading Geist caption font: {e}"))?;
    let size = font_px.max(1) as f32;
    let max_width = max_width.max(1);
    let scale =
        font.as_scaled(size * font.height_unscaled() / font.units_per_em().unwrap_or(1000.0));
    let pad_x = size * 1.1;
    let text_limit = (max_width as f32 - pad_x * 2.0).max(size);

    let words: Vec<&str> = if cue.words.is_empty() {
        cue.text.split_whitespace().collect()
    } else {
        cue.words.iter().map(|w| w.word.as_str()).collect()
    };
    let space_w = scale.h_advance(scale.glyph_id(' '));

    struct LaidWord {
        glyphs: Vec<(ab_glyph::GlyphId, f32)>,
        x0: f32,
        x1: f32,
        highlighted: bool,
    }
    struct LaidLine {
        words: Vec<LaidWord>,
        width: f32,
    }
    let mut lines: Vec<LaidLine> = Vec::new();
    let mut cur_words: Vec<LaidWord> = Vec::new();
    let mut cursor_x = 0.0f32;

    for (idx, word) in words.iter().enumerate() {
        let mut glyphs = Vec::new();
        let mut wx = 0.0f32;
        let mut prev = None;
        for ch in word.chars() {
            let id = scale.glyph_id(ch);
            let gx = wx + prev.map_or(0.0, |p| scale.kern(p, id));
            let end = gx + scale.h_advance(id);
            if end > text_limit && !glyphs.is_empty() {
                break;
            }
            glyphs.push((id, gx));
            wx = end;
            prev = Some(id);
        }
        if glyphs.is_empty() {
            continue;
        }
        let needed = if cur_words.is_empty() {
            wx
        } else {
            cursor_x + space_w + wx
        };
        if !cur_words.is_empty() && needed > text_limit && lines.is_empty() {
            lines.push(LaidLine {
                words: std::mem::take(&mut cur_words),
                width: cursor_x,
            });
            cursor_x = 0.0;
        }
        let word_start = if cur_words.is_empty() {
            0.0
        } else {
            cursor_x + space_w
        };
        if word_start + wx > text_limit && !cur_words.is_empty() {
            break;
        }
        let shifted: Vec<_> = glyphs
            .into_iter()
            .map(|(id, gx)| (id, word_start + gx))
            .collect();
        cursor_x = word_start + wx;
        cur_words.push(LaidWord {
            glyphs: shifted,
            x0: word_start,
            x1: cursor_x,
            highlighted: active_word == Some(idx),
        });
    }
    if !cur_words.is_empty() {
        lines.push(LaidLine {
            words: cur_words,
            width: cursor_x,
        });
    }

    let max_line_w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
    let line_count = lines.len().max(1);
    let is_outline = preset == "outline" || preset == "bold";
    let is_bold = preset == "bold";
    let is_minimal = preset == "minimal";
    let is_karaoke = preset == "karaoke";
    let line_step = size * 1.28;
    let pad_y = size * if is_minimal { 0.42 } else { 0.56 };
    let width = ((max_line_w + pad_x * 2.0).ceil() as u32).clamp(1, max_width);
    let height = (((line_count as f32 * line_step) + pad_y * 2.0).ceil() as u32).max(2);
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let radius = (size * if is_minimal { 0.36 } else { 0.62 }).min(cx.min(cy));
    let mut pixels = vec![0u8; width as usize * height as usize * 4];

    if !is_outline {
        let (bg_rgb, bg_alpha, border_alpha) = if is_minimal {
            ([10.0, 11.0, 15.0], 0.68, 0.10)
        } else if is_karaoke {
            ([8.0, 8.0, 12.0], 0.90, 0.18)
        } else {
            ([10.0, 11.0, 15.0], 0.86, 0.16)
        };
        for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = (i % width as usize) as f32 + 0.5;
            let y = (i / width as usize) as f32 + 0.5;
            let dx = ((x - cx).abs() - (cx - radius)).max(0.0);
            let dy = ((y - cy).abs() - (cy - radius)).max(0.0);
            let dist = dx.hypot(dy) - radius;
            let coverage = (0.5 - dist).clamp(0.0, 1.0);
            let fill = coverage * bg_alpha;
            let border = (coverage - (-0.5 - dist).clamp(0.0, 1.0)) * border_alpha;
            for (dst, channel) in pixel
                .iter_mut()
                .zip([bg_rgb[0], bg_rgb[1], bg_rgb[2], 255.0])
            {
                *dst = (channel * fill * (1.0 - border) + 255.0 * border).round() as u8;
            }
        }
    }

    let first_line_cy = pad_y + line_step * 0.5;
    let baseline_off = 1.0 + (scale.ascent() + scale.descent()) * 0.5;

    // Active-word highlight badge (pill/karaoke) or crisp underline (minimal)
    for (line_idx, line) in lines.iter().enumerate() {
        let left = (width as f32 - line.width) * 0.5;
        let line_cy = first_line_cy + line_idx as f32 * line_step;
        let baseline = line_cy + baseline_off;
        for word in &line.words {
            if !word.highlighted || is_outline {
                continue;
            }
            if is_minimal {
                let ux0 = (left + word.x0).max(2.0).floor() as usize;
                let ux1 = (left + word.x1).min(width as f32 - 2.0).ceil() as usize;
                let uy0 =
                    (baseline + size * 0.18).clamp(0.0, (height as f32 - 3.0).max(0.0)) as usize;
                let uy1 = (uy0 + (size * 0.10).round().max(2.0) as usize).min(height as usize - 1);
                for y in uy0..=uy1 {
                    for x in ux0..=ux1.min(width as usize - 1) {
                        let off = (y * width as usize + x) * 4;
                        if let Some(px) = pixels.get_mut(off..off + 4) {
                            px.copy_from_slice(&[235, 235, 235, 235]);
                        }
                    }
                }
                continue;
            }
            let badge_rgba = if is_karaoke {
                [245.0, 158.0, 11.0, 255.0]
            } else {
                [10.0, 132.0, 255.0, 255.0]
            };
            let hx0 = (left + word.x0 - size * 0.24).max(2.0);
            let hx1 = (left + word.x1 + size * 0.24).min(width as f32 - 2.0);
            let hy0 = (line_cy - size * 0.62).max(2.0);
            let hy1 = (line_cy + size * 0.62).min(height as f32 - 2.0);
            let hcx = (hx0 + hx1) * 0.5;
            let hcy = (hy0 + hy1) * 0.5;
            let hrx = ((hx1 - hx0) * 0.5).max(1.0);
            let hry = ((hy1 - hy0) * 0.5).max(1.0);
            let hr = (size * 0.30).min(hrx.min(hry));
            for y in (hy0.floor() as usize)..=(hy1.ceil() as usize).min(height as usize - 1) {
                for x in (hx0.floor() as usize)..=(hx1.ceil() as usize).min(width as usize - 1) {
                    let dx = ((x as f32 + 0.5 - hcx).abs() - (hrx - hr)).max(0.0);
                    let dy = ((y as f32 + 0.5 - hcy).abs() - (hry - hr)).max(0.0);
                    let dist = dx.hypot(dy) - hr;
                    let a = (0.5 - dist).clamp(0.0, 1.0) * 0.94;
                    if a > 0.001 {
                        let off = (y * width as usize + x) * 4;
                        for (dst, channel) in pixels[off..off + 4].iter_mut().zip(badge_rgba) {
                            *dst = (f32::from(*dst) * (1.0 - a) + channel * a).round() as u8;
                        }
                    }
                }
            }
        }
    }

    for (line_idx, line) in lines.into_iter().enumerate() {
        let left = (width as f32 - line.width) * 0.5;
        let line_cy = first_line_cy + line_idx as f32 * line_step;
        let baseline = line_cy + baseline_off;
        for word in line.words {
            let ink = if word.highlighted {
                if is_bold {
                    [250.0, 204.0, 21.0, 255.0]
                } else if is_karaoke {
                    [9.0, 9.0, 11.0, 255.0]
                } else if is_outline {
                    [56.0, 189.0, 248.0, 255.0]
                } else {
                    [255.0, 255.0, 255.0, 255.0]
                }
            } else {
                [244.0, 246.0, 250.0, 255.0]
            };
            for (id, x) in word.glyphs {
                let glyph = id.with_scale_and_position(scale.scale(), point(left + x, baseline));
                let Some(outline) = font.outline_glyph(glyph) else {
                    continue;
                };
                let bounds = outline.px_bounds();
                if is_outline {
                    let s_off = (size * if is_bold { 0.11 } else { 0.08 }).round().max(1.0) as i32;
                    outline.draw(|gx, gy, coverage| {
                        let alpha = (coverage * if is_bold { 0.94 } else { 0.85 }).clamp(0.0, 1.0);
                        for (dx, dy) in [
                            (-s_off, 0),
                            (s_off, 0),
                            (0, -s_off),
                            (0, s_off),
                            (-s_off, -s_off),
                            (s_off, -s_off),
                            (-s_off, s_off),
                            (s_off, s_off),
                            (0, s_off + 2),
                        ] {
                            let px = bounds.min.x as i32 + gx as i32 + dx;
                            let py = bounds.min.y as i32 + gy as i32 + dy;
                            if (0..width as i32).contains(&px) && (0..height as i32).contains(&py) {
                                let offset = (py as usize * width as usize + px as usize) * 4;
                                for (dst, channel) in pixels[offset..offset + 4]
                                    .iter_mut()
                                    .zip([0.0, 0.0, 0.0, 255.0])
                                {
                                    *dst = (f32::from(*dst) * (1.0 - alpha) + channel * alpha)
                                        .round() as u8;
                                }
                            }
                        }
                    });
                }
                outline.draw(|gx, gy, coverage| {
                    let px = bounds.min.x as i32 + gx as i32;
                    let py = bounds.min.y as i32 + gy as i32;
                    if (0..width as i32).contains(&px) && (0..height as i32).contains(&py) {
                        let offset = (py as usize * width as usize + px as usize) * 4;
                        let alpha = coverage.clamp(0.0, 1.0);
                        for (dst, channel) in pixels[offset..offset + 4].iter_mut().zip(ink) {
                            *dst =
                                (f32::from(*dst) * (1.0 - alpha) + channel * alpha).round() as u8;
                        }
                    }
                });
            }
        }
    }
    Ok((width, height, pixels))
}

fn sampled_texture_with_format(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("reaper-rgba"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn sampled_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    sampled_texture_with_format(device, width, height, wgpu::TextureFormat::Rgba8Unorm)
}

fn upload_frame_with_format(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    view: &mut wgpu::TextureView,
    frame: RgbaFrame<'_>,
    format: wgpu::TextureFormat,
) -> Result<()> {
    let RgbaFrame {
        width,
        height,
        pixels,
    } = frame;
    let max = device.limits().max_texture_dimension_2d;
    ensure!(
        (1..=max).contains(&width) && (1..=max).contains(&height),
        "unsupported RGBA dimensions {width}x{height}"
    );
    ensure!(
        pixels.len() as u64 == u64::from(width) * u64::from(height) * 4,
        "incomplete RGBA frame"
    );
    if view.texture().width() != width
        || view.texture().height() != height
        || view.texture().format() != format
    {
        *view = sampled_texture_with_format(device, width, height, format);
    }
    queue.write_texture(
        view.texture().as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        view.texture().size(),
    );
    Ok(())
}

fn upload_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    view: &mut wgpu::TextureView,
    frame: RgbaFrame<'_>,
) -> Result<()> {
    upload_frame_with_format(device, queue, view, frame, wgpu::TextureFormat::Rgba8Unorm)
}

struct PendingReadback {
    slot: usize,
    submitted: wgpu::SubmissionIndex,
    mapped: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
}

struct FrameBindings {
    screen: wgpu::TextureView,
    webcam: wgpu::TextureView,
    hud: wgpu::TextureView,
    backdrop: wgpu::TextureView,
    caption: wgpu::TextureView,
    watermark: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
}

/// Short-lived wgpu Vulkan compositor. Allocates GPU resources only for the
/// lifetime of an export job and releases 100% of VRAM on Drop.
pub struct GpuCompositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buf: wgpu::Buffer,
    out_width: u32,
    out_height: u32,
    bit_depth: OutputBitDepth,
    target_tex: wgpu::Texture,
    target_view: wgpu::TextureView,
    readback_bufs: [wgpu::Buffer; 2],
    pending: VecDeque<PendingReadback>,
    next_slot: usize,
    bindings: Option<FrameBindings>,
    padded_bytes_per_row: u32,
    adapter_name: String,
    dummy: wgpu::TextureView,
    screen: wgpu::TextureView,
    webcam: wgpu::TextureView,
    backdrop: wgpu::TextureView,
    backdrop_uploaded: bool,
    hud_font_px: u32,
    hud_cache: HashMap<String, wgpu::TextureView>,
    caption_font_px: u32,
    caption_preset: String,
    caption_cache: HashMap<(String, Option<usize>), wgpu::TextureView>,
    watermark: Option<(wgpu::TextureView, [f32; 4])>,
}

impl GpuCompositor {
    pub fn new(out_width: u32, out_height: u32) -> Result<Self> {
        Self::new_with_depth(out_width, out_height, OutputBitDepth::Eight)
    }

    pub fn new_with_depth(
        out_width: u32,
        out_height: u32,
        requested_depth: OutputBitDepth,
    ) -> Result<Self> {
        pollster::block_on(Self::new_async(out_width, out_height, requested_depth))
    }

    async fn new_async(
        out_width: u32,
        out_height: u32,
        requested_depth: OutputBitDepth,
    ) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                ..Default::default()
            })
            .await
            .map_err(|e| anyhow!("no Vulkan GPU adapter found: {e}"))?;
        let adapter_name = adapter.get_info().name.clone();

        let bit_depth = requested_depth;

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("reaper-render-device"),
                ..Default::default()
            })
            .await
            .map_err(|e| anyhow!("request_device failed: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("reaper-compositor-wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compositor.wgsl").into()),
        });

        let texture_binding = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("reaper-compositor-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_binding(1),
                texture_binding(3),
                texture_binding(4),
                texture_binding(5),
                texture_binding(6),
                texture_binding(7),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("reaper-compositor-pl"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let target_format = bit_depth.texture_format();
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("reaper-compositor-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("reaper-frame-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("reaper-uniforms"),
            size: std::mem::size_of::<CompositorUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let target_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("reaper-output-target"),
            size: wgpu::Extent3d {
                width: out_width,
                height: out_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        // Both Rgba8Unorm and Rgb10a2Unorm are 4 bytes per pixel in GPU memory.
        let unpadded = out_width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded.div_ceil(align) * align;
        let readback_bufs = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("reaper-readback"),
                size: (padded_bytes_per_row as u64) * (out_height as u64),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            })
        });
        let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let dummy = sampled_texture(&device, 1, 1);
        Ok(Self {
            screen: sampled_texture(&device, 1, 1),
            webcam: sampled_texture(&device, 1, 1),
            backdrop: sampled_texture(&device, 1, 1),
            backdrop_uploaded: false,
            dummy,
            hud_font_px: 0,
            hud_cache: HashMap::new(),
            caption_font_px: 0,
            caption_preset: String::new(),
            caption_cache: HashMap::new(),
            watermark: None,
            device,
            queue,
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buf,
            out_width,
            out_height,
            bit_depth,
            target_tex,
            target_view,
            readback_bufs,
            pending: VecDeque::with_capacity(2),
            next_slot: 0,
            bindings: None,
            padded_bytes_per_row,
            adapter_name,
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub fn output_bit_depth(&self) -> OutputBitDepth {
        self.bit_depth
    }

    pub fn set_backdrop_image(&mut self, frame: RgbaFrame<'_>) -> Result<()> {
        upload_frame(&self.device, &self.queue, &mut self.backdrop, frame)?;
        self.backdrop_uploaded = true;
        Ok(())
    }

    /// Composites `image` (straight-alpha RGBA, already at its output size) at `rect` on
    /// every frame, over everything else.
    pub fn set_watermark(&mut self, image: RgbaFrame<'_>, rect: [f32; 4]) -> Result<()> {
        let mut view = self.dummy.clone();
        upload_frame(&self.device, &self.queue, &mut view, image)?;
        self.watermark = Some((view, rect));
        Ok(())
    }

    pub fn render_frame_rgba(
        &mut self,
        src_rgba: &[u8],
        src_width: u32,
        src_height: u32,
        params: &FrameRenderParams<'_>,
    ) -> Result<Vec<u8>> {
        ensure!(
            self.pending.is_empty(),
            "GPU readback queue already has pending frames"
        );
        self.submit_frame_rgba(src_rgba, src_width, src_height, params)?;
        let bpp = self.bit_depth.output_bytes_per_pixel() as usize;
        let mut out = Vec::with_capacity(self.out_width as usize * self.out_height as usize * bpp);
        self.read_frame_rgba(&mut out)?;
        Ok(out)
    }

    pub fn submit_frame_rgba(
        &mut self,
        src_rgba: &[u8],
        src_width: u32,
        src_height: u32,
        params: &FrameRenderParams<'_>,
    ) -> Result<()> {
        self.submit_frame_with_format(
            src_rgba,
            src_width,
            src_height,
            wgpu::TextureFormat::Rgba8Unorm,
            params,
        )
    }

    /// Uploads packed `Rgb10a2Unorm` screen pixels (4 bytes/pixel) so 10-bit masters
    /// stay 10-bit end-to-end from decode through GPU compositing to 10-bit HEVC/AV1 encode.
    pub fn submit_frame_rgb10a2(
        &mut self,
        src_rgb10a2: &[u8],
        src_width: u32,
        src_height: u32,
        params: &FrameRenderParams<'_>,
    ) -> Result<()> {
        self.submit_frame_with_format(
            src_rgb10a2,
            src_width,
            src_height,
            wgpu::TextureFormat::Rgb10a2Unorm,
            params,
        )
    }

    fn submit_frame_with_format(
        &mut self,
        src_pixels: &[u8],
        src_width: u32,
        src_height: u32,
        src_format: wgpu::TextureFormat,
        params: &FrameRenderParams<'_>,
    ) -> Result<()> {
        ensure!(
            self.pending.len() < self.readback_bufs.len(),
            "GPU readback queue is full"
        );
        upload_frame_with_format(
            &self.device,
            &self.queue,
            &mut self.screen,
            RgbaFrame {
                pixels: src_pixels,
                width: src_width,
                height: src_height,
            },
            src_format,
        )?;
        if let Some(bg_img) = params.backdrop_image {
            upload_frame(&self.device, &self.queue, &mut self.backdrop, bg_img)?;
            self.backdrop_uploaded = true;
        }
        let webcam = params.webcam.filter(|cam| cam.config.enabled);
        let mut rect = [0.0; 4];
        let mut flags = [0.0; 4];
        let mut crop = [0.0; 4];
        let wc_fx = if let Some(camera) = webcam {
            upload_frame(&self.device, &self.queue, &mut self.webcam, camera.image)?;
            let cfg = camera.config;
            let layout = webcam_layout_in(
                cfg,
                params.source_t_ms,
                self.out_width as f32,
                self.out_height as f32,
                params.scale,
                params.safe_rect,
                params.webcam_panel,
                params.radius,
                params.pixel_scale,
            );
            rect = layout.rect;
            flags = [
                1.0,
                u8::from(cfg.mirror) as f32,
                u8::from(cfg.border) as f32,
                cfg.crop_zoom.clamp(1.0, 2.5) as f32,
            ];
            crop = [
                cfg.crop_x.clamp(-0.5, 0.5) as f32,
                cfg.crop_y.clamp(-0.5, 0.5) as f32,
                0.4,
                layout.radius,
            ];
            [
                layout.opacity,
                cfg.bg_blur.clamp(0.0, 1.0) as f32,
                params.dip_black.clamp(0.0, 1.0),
                params.pixel_scale.max(0.01),
            ]
        } else {
            [0.0, 0.0, params.dip_black.clamp(0.0, 1.0), 0.0]
        };
        let pad = params.padding.max(0.0);
        let [fw, mut fh] = params.content_size.unwrap_or([
            (self.out_width as f32 - pad * 2.0).max(2.0),
            (self.out_height as f32 - pad * 2.0).max(2.0),
        ]);
        let bar = if params.browser_bar {
            browser_bar_height(fw)
        } else {
            0.0
        };
        if params.content_size.is_none() {
            fh = (fh - bar).max(2.0);
        }
        let [fx, fy] = params.frame_origin.unwrap_or([
            ((self.out_width as f32 - fw) * 0.5).round(),
            ((self.out_height as f32 - fh - bar) * 0.5).round() + bar,
        ]);
        let unit = fh / 1080.0;
        let font_px = (22.0 * unit).round().max(1.0) as u32;
        if font_px != self.hud_font_px {
            self.hud_font_px = font_px;
            self.hud_cache.clear();
        }
        let mut hud_view = &self.dummy;
        let mut hud_rect = [0.0; 4];
        let mut hud_alpha = 0.0;
        if let Some(hud) = params.hud.filter(|h| h.alpha > 0.0 && !h.label.is_empty()) {
            if !self.hud_cache.contains_key(hud.label) {
                let (w, h, pixels) = rasterize_pill(hud.label, font_px, self.out_width)?;
                let mut view = self.dummy.clone();
                upload_frame(
                    &self.device,
                    &self.queue,
                    &mut view,
                    RgbaFrame {
                        pixels: &pixels,
                        width: w,
                        height: h,
                    },
                )?;
                self.hud_cache.insert(hud.label.to_owned(), view);
            }
            if let Some(view) = self.hud_cache.get(hud.label) {
                let w = view.texture().width() as f32;
                let h = view.texture().height() as f32;
                hud_view = view;
                let (x, y) = place_in_safe(
                    fx + (fw - w) / 2.0,
                    fy + fh - h - 36.0 * unit,
                    w,
                    h,
                    params.safe_rect,
                    0.0,
                    unit,
                );
                hud_rect = [x, y, w, h];
                hud_alpha = hud.alpha.clamp(0.0, 1.0);
            }
        }

        let default_cap_style = CaptionStyle::default();
        let cap_style = params.caption_style.unwrap_or(&default_cap_style);
        let cap_scale = cap_style.font_scale.clamp(0.75, 1.5) as f32;
        let canvas_unit = (self.out_width.min(self.out_height) as f32 / 1080.0).max(unit);
        let cap_font_px = (30.0 * canvas_unit * cap_scale).round().max(12.0) as u32;
        if cap_font_px != self.caption_font_px || self.caption_preset != cap_style.preset {
            self.caption_font_px = cap_font_px;
            self.caption_preset.clone_from(&cap_style.preset);
            self.caption_cache.clear();
        }
        let mut caption_view = &self.dummy;
        let mut caption_rect = [0.0; 4];
        let mut caption_alpha = 0.0;
        if let Some(cap) = params
            .caption
            .filter(|c| c.alpha > 0.0 && !c.cue.text.trim().is_empty())
        {
            let key = (cap.cue.id.clone(), cap.active_word);
            if !self.caption_cache.contains_key(&key) {
                if self.caption_cache.len() > 64 {
                    self.caption_cache.clear();
                }
                let safe_w = params
                    .safe_rect
                    .map_or(self.out_width, |s| s[2].max(64.0) as u32);
                let max_cap_w = ((fw * 0.88).round() as u32).clamp(64, self.out_width.min(safe_w));
                let (w, h, pixels) = rasterize_caption_pill(
                    cap.cue,
                    cap.active_word,
                    cap_font_px,
                    max_cap_w,
                    &cap_style.preset,
                )?;
                let mut view = self.dummy.clone();
                upload_frame(
                    &self.device,
                    &self.queue,
                    &mut view,
                    RgbaFrame {
                        pixels: &pixels,
                        width: w,
                        height: h,
                    },
                )?;
                self.caption_cache.insert(key.clone(), view);
            }
            if let Some(view) = self.caption_cache.get(&key) {
                let w = view.texture().width() as f32;
                let h = view.texture().height() as f32;
                let bottom_offset = if hud_alpha > 0.01 {
                    hud_rect[3] + 50.0 * unit
                } else {
                    40.0 * unit
                };
                let cy = match cap_style.position.as_str() {
                    "top" => fy + 36.0 * unit,
                    "center" => fy + (fh - h) * 0.5,
                    _ => fy + fh - h - bottom_offset,
                };
                caption_view = view;
                let hud_room = if hud_alpha > 0.01 {
                    hud_rect[3] + 10.0 * unit
                } else {
                    0.0
                };
                let (x, y) = place_in_safe(
                    fx + (fw - w) * 0.5,
                    cy,
                    w,
                    h,
                    params.safe_rect,
                    hud_room,
                    unit,
                );
                let lifted = format::lift_clear_of(
                    format::Rect {
                        x: f64::from(x),
                        y: f64::from(y),
                        w: f64::from(w),
                        h: f64::from(h),
                    },
                    self.watermark.as_ref().map(|(_, r)| format::Rect {
                        x: f64::from(r[0]),
                        y: f64::from(r[1]),
                        w: f64::from(r[2]),
                        h: f64::from(r[3]),
                    }),
                    f64::from(12.0 * unit),
                );
                caption_rect = [x, lifted.y as f32, w, h];
                caption_alpha = cap.alpha.clamp(0.0, 1.0);
            }
        }

        let effective_backdrop_kind =
            if params.backdrop_kind == BackdropKind::Image && !self.backdrop_uploaded {
                BackdropKind::Gradient
            } else {
                params.backdrop_kind
            };
        let uniforms = CompositorUniforms {
            out_size: [self.out_width as f32, self.out_height as f32],
            _pad0: [0.0, 0.0],
            webcam_rect: rect,
            webcam_flags: flags,
            webcam_crop: crop,
            webcam_fx: wc_fx,
            hud_rect,
            caption_rect,
            hud_alpha,
            scene_alpha: params.scene_alpha.clamp(0.0, 1.0),
            browser_bar_height: bar,
            caption_alpha,
            view_rect: params.view_rect,
            wm_rect: self.watermark.as_ref().map_or([0.0; 4], |(_, r)| *r),
            wm_params: [
                if self.watermark.is_some() { 1.0 } else { 0.0 },
                params.frame_pitch_deg.clamp(-35.0, 35.0),
                params.frame_yaw_deg.clamp(-35.0, 35.0),
                params.frame_roll_deg.clamp(-20.0, 20.0),
            ],
            film_params: [
                params.frame_dof.clamp(0.0, 1.0),
                params.frame_grain.clamp(0.0, 1.0),
                params.frame_vignette.clamp(0.0, 1.0),
                if params.webcam_cutout { 1.0 } else { 0.0 },
            ],
            frame_rect: [fx, fy, fw, fh],
            cam_params: [
                params.scale,
                params.center_x,
                params.center_y,
                params.radius.max(0.0).min(fw.min(fh) / 2.0),
            ],
            vel_params: [
                params.vel_x_uv,
                params.vel_y_uv,
                params.vel_scale,
                params.frame_tilt.clamp(0.0, 1.0),
            ],
            cursor_params: [
                params.cursor_x,
                params.cursor_y,
                params.cursor_scale,
                if params.draw_cursor { 1.0 } else { 0.0 },
            ],
            cursor_fx: [
                params.cursor_click_scale.max(0.0),
                params.cursor_opacity.clamp(0.0, 1.0),
                params.ripple_progress.unwrap_or(-1.0),
                f32::from(params.cursor_shape),
            ],
            cursor_vel: [
                params.cursor_vel_x_uv,
                params.cursor_vel_y_uv,
                if self.bit_depth == OutputBitDepth::Ten {
                    1.0
                } else {
                    0.0
                },
                params.backdrop_blur.clamp(0.0, 1.0),
            ],
            backdrop_params: [
                effective_backdrop_kind.uniform(),
                if params.halftone { 1.0 } else { 0.0 },
                (params.grad_angle_deg - 90.0).to_radians(),
                params.frame_index as f32,
            ],
            shadow_params: {
                let s = params.shadow.max(0.0);
                if s > 0.0 {
                    let k = params.pixel_scale.max(0.01);
                    [0.18 + s * 0.5, s * 32.0 * k, s * 22.0 * k, 0.0]
                } else {
                    [0.0; 4]
                }
            },
            color_a: [params.color_a[0], params.color_a[1], params.color_a[2], 1.0],
            color_b: [params.color_b[0], params.color_b[1], params.color_b[2], 1.0],
            color_c: [params.color_c[0], params.color_c[1], params.color_c[2], 1.0],
        };
        self.queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));

        let webcam_view = if webcam.is_some() {
            &self.webcam
        } else {
            &self.dummy
        };
        let backdrop_view = if self.backdrop_uploaded {
            &self.backdrop
        } else {
            &self.dummy
        };
        let watermark_view = self.watermark.as_ref().map_or(&self.dummy, |(v, _)| v);
        if self.bindings.as_ref().is_none_or(|bindings| {
            bindings.screen != self.screen
                || bindings.webcam != *webcam_view
                || bindings.hud != *hud_view
                || bindings.backdrop != *backdrop_view
                || bindings.caption != *caption_view
                || bindings.watermark != *watermark_view
        }) {
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("reaper-compositor-bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&self.screen),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(webcam_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(hud_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(backdrop_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(caption_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(watermark_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });

            self.bindings = Some(FrameBindings {
                screen: self.screen.clone(),
                webcam: webcam_view.clone(),
                hud: hud_view.clone(),
                backdrop: backdrop_view.clone(),
                caption: caption_view.clone(),
                watermark: watermark_view.clone(),
                bind_group,
            });
        }
        let bindings = self
            .bindings
            .as_ref()
            .context("missing compositor bindings")?;
        let slot = self.next_slot;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("reaper-compositor-enc"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reaper-compositor-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bindings.bind_group, &[]);
            pass.draw(0..3, 0..1);
        }

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.target_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback_bufs[slot],
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_bytes_per_row),
                    rows_per_image: Some(self.out_height),
                },
            },
            wgpu::Extent3d {
                width: self.out_width,
                height: self.out_height,
                depth_or_array_layers: 1,
            },
        );
        let submitted = self.queue.submit(Some(encoder.finish()));

        let (tx, mapped) = mpsc::channel();
        self.readback_bufs[slot]
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        self.pending.push_back(PendingReadback {
            slot,
            submitted,
            mapped,
        });
        self.next_slot = (slot + 1) % self.readback_bufs.len();
        Ok(())
    }

    pub fn read_frame_rgba(&mut self, mut out: impl Write) -> Result<bool> {
        let Some(pending) = self.pending.pop_front() else {
            return Ok(false);
        };
        let buffer = &self.readback_bufs[pending.slot];
        let result = (|| -> Result<()> {
            self.device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(pending.submitted),
                    timeout: None,
                })
                .context("waiting for GPU readback")?;
            pending
                .mapped
                .recv()
                .context("gpu readback channel closed")?
                .map_err(|e| anyhow!("gpu map_async failed: {e:?}"))?;
            let mapped = buffer
                .slice(..)
                .get_mapped_range()
                .map_err(|e| anyhow!("gpu get_mapped_range failed: {e:?}"))?;
            let row_bytes = self.out_width as usize * 4;
            let stride = self.padded_bytes_per_row as usize;
            match self.bit_depth {
                OutputBitDepth::Eight => {
                    if stride == row_bytes {
                        out.write_all(&mapped)?;
                    } else {
                        for row in mapped.chunks_exact(stride) {
                            out.write_all(&row[..row_bytes])?;
                        }
                    }
                }
                OutputBitDepth::Ten => {
                    // Unpack Rgb10a2Unorm (4 B/px) into FFmpeg rgba64le (8 B/px, true 10-bit RGB).
                    let mut row_out = vec![0u8; self.out_width as usize * 8];
                    for row in mapped.chunks_exact(stride) {
                        for (src_px, dst_px) in row[..row_bytes]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(row_out.as_chunks_mut::<8>().0.iter_mut())
                        {
                            let packed = u32::from_le_bytes(*src_px);
                            let r = expand_10bit_to_16bit(packed).to_le_bytes();
                            let g = expand_10bit_to_16bit(packed >> 10).to_le_bytes();
                            let b = expand_10bit_to_16bit(packed >> 20).to_le_bytes();
                            let a = (((packed >> 30) & 0x3) * 0x5555) as u16;
                            let a_le = a.to_le_bytes();
                            dst_px[0..2].copy_from_slice(&r);
                            dst_px[2..4].copy_from_slice(&g);
                            dst_px[4..6].copy_from_slice(&b);
                            dst_px[6..8].copy_from_slice(&a_le);
                        }
                        out.write_all(&row_out)?;
                    }
                }
            }
            Ok(())
        })();
        buffer.unmap();
        result?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    #[test]
    fn safe_placement_keeps_items_off_both_platform_bars() {
        let safe = Some([59.0, 211.0, 891.0, 1325.0]);
        assert_eq!(
            place_in_safe(400.0, 1800.0, 300.0, 80.0, safe, 0.0, 2.0).1,
            1432.0
        );
        assert_eq!(
            place_in_safe(400.0, 64.0, 300.0, 80.0, safe, 0.0, 2.0).1,
            235.0
        );
        assert_eq!(
            place_in_safe(0.0, 600.0, 300.0, 80.0, safe, 0.0, 2.0),
            (59.0, 600.0)
        );
        assert_eq!(
            place_in_safe(400.0, 64.0, 300.0, 80.0, None, 0.0, 2.0),
            (400.0, 64.0)
        );
    }

    static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn gpu_lock() -> MutexGuard<'static, ()> {
        GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn params<'a>() -> FrameRenderParams<'a> {
        FrameRenderParams {
            padding: 36.0,
            content_size: None,
            browser_bar: false,
            radius: 16.0,
            shadow: 0.6,
            frame_tilt: 0.0,
            frame_pitch_deg: 0.0,
            frame_yaw_deg: 0.0,
            frame_roll_deg: 0.0,
            frame_dof: 0.0,
            frame_grain: 0.0,
            frame_vignette: 0.0,
            webcam_cutout: false,
            backdrop_kind: BackdropKind::Gradient,
            backdrop_image: None,
            backdrop_blur: 0.0,
            halftone: true,
            grad_angle_deg: 135.0,
            color_a: parse_hex_rgb("#5B8A72"),
            color_b: parse_hex_rgb("#3F6B56"),
            color_c: parse_hex_rgb("#1E382C"),
            scale: 1.5,
            center_x: 0.6,
            center_y: 0.4,
            vel_x_uv: 0.02,
            vel_y_uv: 0.01,
            vel_scale: 0.0,
            cursor_x: 0.6,
            cursor_y: 0.4,
            cursor_vel_x_uv: 0.0,
            cursor_vel_y_uv: 0.0,
            cursor_shape: 0,
            cursor_scale: 1.2,
            cursor_click_scale: 1.0,
            cursor_opacity: 1.0,
            draw_cursor: true,
            ripple_progress: Some(0.35),
            frame_index: 1,
            scene_alpha: 1.0,
            dip_black: 0.0,
            source_t_ms: 0.0,
            webcam: None,
            hud: None,
            caption: None,
            caption_style: None,
            view_rect: FULL_VIEW,
            pixel_scale: 1.0,
            safe_rect: None,
            webcam_panel: None,
            frame_origin: None,
        }
    }

    #[test]
    fn gpu_compositor_renders_valid_frame_on_vulkan_adapter() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360).expect("Vulkan GPU adapter required");
        assert!(!comp.adapter_name().is_empty());
        let src = vec![200u8; 320 * 180 * 4];
        let params = params();
        let out = comp.render_frame_rgba(&src, 320, 180, &params).unwrap();
        assert_eq!(out.len(), 640 * 360 * 4);
        // Center pixel inside screen frame should be bright (~200), corner pixel should be sage green backdrop
        let center_idx = (180 * 640 + 320) * 4;
        assert!(out[center_idx] > 150);
        let corner_idx = (4 * 640 + 4) * 4;
        assert!(out[corner_idx + 1] > out[corner_idx]); // sage green G > R
    }

    #[test]
    fn webcam_crop_mirror_and_corner_anchor_reach_the_gpu() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360).unwrap();
        eprintln!("Webcam pixel checks on {}", comp.adapter_name());
        let src = [120, 120, 120, 255];
        let camera: Vec<u8> = (0..160 * 80)
            .flat_map(|i| match i % 160 {
                40..80 => [240, 10, 10, 255],
                80..120 => [10, 240, 10, 255],
                _ => [10, 10, 240, 255],
            })
            .collect();
        let mut cfg = WebcamConfig {
            enabled: true,
            x: 1.0,
            y: 1.0,
            size: 0.25,
            mirror: false,
            ..Default::default()
        };
        let mut draw = |config: &WebcamConfig, scale| {
            let mut p = params();
            p.padding = 0.0;
            p.scale = scale;
            p.webcam = Some(WebcamFrame {
                config,
                image: RgbaFrame {
                    pixels: &camera,
                    width: 160,
                    height: 80,
                },
            });
            comp.render_frame_rgba(&src, 1, 1, &p).unwrap()
        };
        let pixel = |frame: &[u8], x: usize, y: usize| -> [u8; 3] {
            let i: usize = (y * 640 + x) * 4;
            frame[i..i + 3].try_into().unwrap()
        };
        let full = draw(&cfg, 1.0);
        assert_eq!(pixel(&full, 555, 307), [240, 10, 10]);
        assert_eq!(pixel(&full, 618, 307), [10, 240, 10]);
        assert_ne!(pixel(&full, 543, 263), [240, 10, 10]); // circle corner
        assert!(pixel(&full, 587, 354)[0] < 120); // shadow over screen
        assert!(pixel(&full, 631, 307)[0] > 45); // inner white rim
        cfg.border = false;
        cfg.mirror = true;
        let flipped = draw(&cfg, 1.0);
        assert_eq!(pixel(&flipped, 555, 307), [10, 240, 10]);
        assert!(pixel(&flipped, 631, 307)[1] < 12);
        cfg.crop_zoom = 2.0;
        cfg.crop_x = 0.5;
        assert_eq!(pixel(&draw(&cfg, 1.0), 610, 307), [10, 240, 10]);

        cfg.crop_zoom = 1.0;
        cfg.crop_x = 0.0;
        let small = draw(&cfg, 2.0);
        assert_ne!(pixel(&small, 555, 307), [10, 240, 10]);
        assert_eq!(pixel(&small, 630, 321), [240, 10, 10]);
        assert_eq!(pixel(&small, 598, 350), pixel(&flipped, 583, 350));
        cfg.auto_shrink_on_zoom = false;
        assert_eq!(pixel(&draw(&cfg, 2.0), 555, 307), [10, 240, 10]);
    }

    #[test]
    fn transparent_scene_hides_webcam_face_rim_and_shadow() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(320, 180).unwrap();
        let mut p = params();
        p.scene_alpha = 0.0;
        let base = comp.render_frame_rgba(&[80; 4], 1, 1, &p).unwrap();
        let config = WebcamConfig {
            enabled: true,
            ..Default::default()
        };
        p.webcam = Some(WebcamFrame {
            config: &config,
            image: RgbaFrame {
                pixels: &[250, 8, 8, 255],
                width: 1,
                height: 1,
            },
        });
        assert_eq!(comp.render_frame_rgba(&[80; 4], 1, 1, &p).unwrap(), base);
    }

    #[test]
    fn webcam_shadow_and_rim_grow_with_the_export_scale() -> Result<()> {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360)?;
        let src = [100, 100, 100, 255];
        let config = WebcamConfig {
            enabled: true,
            border: true,
            y: 0.3,
            ..Default::default()
        };
        let mut p = plain();
        let base = comp.render_frame_rgba(&src, 1, 1, &p)?;
        let layout = webcam_layout_in(&config, 0.0, 640.0, 360.0, 1.0, None, None, 0.0, 1.0);
        let [x, y, w, h] = layout.rect;
        let cx = (x + w / 2.0) as usize;
        let below = (y + h + 36.0) as usize;
        let inside_rim = (y + h - 2.5) as usize;
        let mut sample = |scale: f32| -> Result<(u8, u8)> {
            p.pixel_scale = scale;
            p.webcam = Some(WebcamFrame {
                config: &config,
                image: RgbaFrame {
                    pixels: &[250, 8, 8, 255],
                    width: 1,
                    height: 1,
                },
            });
            let frame = comp.render_frame_rgba(&src, 1, 1, &p)?;
            Ok((
                rgb(&frame, 640, cx, below)[0],
                rgb(&frame, 640, cx, inside_rim)[1],
            ))
        };
        let (shadow_1x, rim_1x) = sample(1.0)?;
        let (shadow_2x, rim_2x) = sample(2.0)?;
        assert_eq!(shadow_1x, rgb(&base, 640, cx, below)[0]);
        assert!(shadow_2x < shadow_1x, "shadow {shadow_2x} vs {shadow_1x}");
        assert!(rim_2x > rim_1x, "rim {rim_2x} vs {rim_1x}");
        Ok(())
    }

    #[test]
    fn transparent_scene_hides_keystrokes_and_captions() -> Result<()> {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360)?;
        let src = [100, 100, 100, 255];
        let cue = CaptionCue {
            id: "cap-1".into(),
            start_ms: 0,
            end_ms: 2_000,
            text: "Fades with the scene".into(),
            words: Vec::new(),
        };
        let mut p = plain();
        p.scene_alpha = 0.0;
        let base = comp.render_frame_rgba(&src, 1, 1, &p)?;
        p.hud = Some(ActiveKeystroke {
            label: "Ctrl + S",
            alpha: 1.0,
        });
        p.caption = active_caption(std::slice::from_ref(&cue), 900.0);
        assert_eq!(comp.render_frame_rgba(&src, 1, 1, &p)?, base);
        p.scene_alpha = 1.0;
        let lit = comp.render_frame_rgba(&src, 1, 1, &p)?;
        p.hud = None;
        p.caption = None;
        assert_ne!(lit, comp.render_frame_rgba(&src, 1, 1, &p)?);
        Ok(())
    }

    #[test]
    fn keystroke_timing_uses_latest_source_event() {
        let events = [
            KeystrokeEvent {
                t_ms: 500,
                label: "Enter".into(),
            },
            KeystrokeEvent {
                t_ms: 2200,
                label: "Ctrl + S".into(),
            },
            KeystrokeEvent {
                t_ms: 2200,
                label: "Super + Shift + K".into(),
            },
        ];
        let at = |t| active_keystroke(&events, t);
        assert!(at(499.0).is_none());
        for (t, alpha) in [
            (500.0, 0.0),
            (570.0, 0.5),
            (640.0, 1.0),
            (1660.0, 1.0),
            (1780.0, 0.5),
        ] {
            assert_eq!(at(t).unwrap().alpha, alpha);
        }
        assert!(at(1900.0).is_none());
        assert_eq!(at(2440.0).unwrap().label, "Super + Shift + K");
    }

    #[test]
    fn gpu_hud_draws_cached_text_at_bottom_center_and_fades_out() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(960, 572).unwrap();
        eprintln!("HUD pixel checks on {}", comp.adapter_name());
        let mut p = params();
        p.padding = 16.0;
        let src = [128, 128, 128, 255];
        let off = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        let label = "Ctrl + S";
        p.hud = Some(ActiveKeystroke { label, alpha: 1.0 });
        let on = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        let cached = comp.hud_cache[label].clone();
        let mut bright = 0;
        let mut dark = 0;
        for (i, (a, b)) in on
            .as_chunks::<4>()
            .0
            .iter()
            .zip(off.as_chunks::<4>().0)
            .enumerate()
        {
            if a == b {
                continue;
            }
            let (x, y) = (i % 960, i / 960);
            assert!((440..520).contains(&x) && (516..538).contains(&y));
            bright += usize::from(a[0] > 205);
            dark += usize::from(a[0] < 35);
        }
        assert!(bright > 10 && dark > 200, "bright {bright}, dark {dark}");
        p.hud = Some(ActiveKeystroke { label, alpha: 0.5 });
        let half = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        assert_eq!(comp.hud_cache[label], cached);
        for ((a, b), c) in off.iter().zip(&on).zip(&half) {
            assert!((i16::from(*a) + i16::from(*b) - 2 * i16::from(*c)).abs() <= 2);
        }
        p.hud = Some(ActiveKeystroke { label, alpha: 0.0 });
        assert_eq!(comp.render_frame_rgba(&src, 1, 1, &p).unwrap(), off);
    }

    fn rgb(frame: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
        let i = (y * width + x) * 4;
        [frame[i], frame[i + 1], frame[i + 2]]
    }

    fn close(a: [u8; 3], b: [f32; 3], tol: f32) -> bool {
        a.iter()
            .zip(b)
            .all(|(&x, y)| (f32::from(x) - y * 255.0).abs() <= tol)
    }

    fn plain<'a>() -> FrameRenderParams<'a> {
        let mut p = params();
        p.halftone = false;
        p.shadow = 0.0;
        p.scale = 1.0;
        p.center_x = 0.5;
        p.center_y = 0.5;
        p.vel_x_uv = 0.0;
        p.vel_y_uv = 0.0;
        p.ripple_progress = None;
        p.draw_cursor = false;
        p
    }

    fn gradient_at(
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        angle_deg: f32,
        p: &FrameRenderParams,
    ) -> [f32; 3] {
        let rad = (angle_deg - 90.0).to_radians();
        let (dx, dy) = (rad.cos(), rad.sin());
        let half = (dx * w).abs() * 0.5 + (dy * h).abs() * 0.5;
        let t = (((x - w / 2.0) * dx + (y - h / 2.0) * dy) / (2.0 * half) + 0.5).clamp(0.0, 1.0);
        let (a, b, f) = if t < 0.52 {
            (p.color_a, p.color_b, t / 0.52)
        } else {
            (p.color_b, p.color_c, (t - 0.52) / 0.48)
        };
        [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * f)
    }

    #[test]
    fn backdrop_honors_kind_and_gradient_vector_in_pixel_space() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360).unwrap();
        let mut p = plain();
        p.padding = 60.0;
        let src = [128, 128, 128, 255];
        p.backdrop_kind = BackdropKind::Solid;
        let solid = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        assert!(close(rgb(&solid, 640, 2, 2), p.color_a, 0.6));
        assert!(close(rgb(&solid, 640, 637, 357), p.color_a, 0.6));
        p.backdrop_kind = BackdropKind::Transparent;
        let clear = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        assert_eq!(rgb(&clear, 640, 2, 2), [17, 17, 19]);
        p.backdrop_kind = BackdropKind::Gradient;
        p.grad_angle_deg = 120.0;
        let grad = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        for (x, y) in [
            (0, 0),
            (639, 0),
            (320, 20),
            (20, 300),
            (639, 359),
            (600, 180),
        ] {
            let want = gradient_at(x as f32 + 0.5, y as f32 + 0.5, 640.0, 360.0, 120.0, &p);
            let got = rgb(&grad, 640, x, y);
            assert!(close(got, want, 2.0), "({x},{y}) {got:?} vs {want:?}");
        }
        assert_eq!(BackdropKind::parse("mesh"), BackdropKind::Gradient);
        assert_eq!(BackdropKind::parse("solid"), BackdropKind::Solid);
        assert_eq!(
            BackdropKind::parse("transparent"),
            BackdropKind::Transparent
        );
    }

    #[test]
    fn halftone_repeats_every_16_px_with_dark_and_light_dots() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360).unwrap();
        let mut p = plain();
        p.padding = 60.0;
        p.backdrop_kind = BackdropKind::Solid;
        p.halftone = true;
        let f = comp
            .render_frame_rgba(&[128, 128, 128, 255], 1, 1, &p)
            .unwrap();
        let base = rgb(&f, 640, 8, 8);
        assert!(close(base, p.color_a, 0.6));
        for (x, y) in [(4, 4), (12, 12), (20, 20), (36, 4)] {
            assert!(rgb(&f, 640, x, y)[1] < base[1], "dark dot at ({x},{y})");
        }
        for (x, y) in [(12, 4), (4, 12), (28, 20)] {
            assert!(rgb(&f, 640, x, y)[1] > base[1], "light dot at ({x},{y})");
        }
    }

    #[test]
    fn frame_shadow_scales_with_strength() {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360).unwrap();
        let mut p = plain();
        p.padding = 60.0;
        p.backdrop_kind = BackdropKind::Solid;
        let src = [128, 128, 128, 255];
        let none = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        p.shadow = 0.3;
        let soft = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        p.shadow = 1.0;
        let deep = comp.render_frame_rgba(&src, 1, 1, &p).unwrap();
        assert!(close(rgb(&none, 640, 320, 310), p.color_a, 0.6));
        let at = |f: &[u8], y| rgb(f, 640, 320, y)[1];
        assert!(at(&deep, 310) < at(&soft, 310) && at(&soft, 310) < at(&none, 310));
        assert!(at(&deep, 352) < at(&soft, 352));
        assert!(
            at(&deep, 30) > at(&deep, 330),
            "the shadow drops below the frame"
        );
    }

    fn cursor_pixels(comp: &mut GpuCompositor, p: &FrameRenderParams) -> (usize, usize, usize) {
        let src = [128, 128, 128, 255];
        let mut off = p.clone();
        off.draw_cursor = false;
        let base = comp.render_frame_rgba(&src, 1, 1, &off).unwrap();
        let on = comp.render_frame_rgba(&src, 1, 1, p).unwrap();
        let mut changed = 0;
        let mut dark = 0;
        let mut white = 0;
        for (a, b) in on.as_chunks::<4>().0.iter().zip(base.as_chunks::<4>().0) {
            if a == b {
                continue;
            }
            changed += 1;
            dark += usize::from(a[0] < 30);
            white += usize::from(a[0] > 230);
        }
        (changed, dark, white)
    }

    #[test]
    fn vector_arrow_cursor_scales_with_resolution_click_and_fades() {
        let _guard = gpu_lock();
        let mut p = plain();
        p.padding = 0.0;
        p.cursor_x = 0.5;
        p.cursor_y = 0.5;
        p.cursor_scale = 1.0;
        p.draw_cursor = true;
        let mut small = GpuCompositor::new(640, 360).unwrap();
        let (n_small, _, _) = cursor_pixels(&mut small, &p);
        let mut big = GpuCompositor::new(1280, 720).unwrap();
        let (n_big, dark, white) = cursor_pixels(&mut big, &p);
        assert!(dark > 40 && white > 20, "dark {dark} white {white}");
        let ratio = n_big as f32 / n_small as f32;
        assert!((3.0..5.0).contains(&ratio), "resolution ratio {ratio}");
        let mut pc = p.clone();
        pc.cursor_click_scale = 0.8;
        let (n_click, _, _) = cursor_pixels(&mut small, &pc);
        assert!(n_click < n_small, "{n_click} vs {n_small}");
        pc.cursor_click_scale = 1.0;
        pc.cursor_opacity = 0.0;
        assert_eq!(cursor_pixels(&mut small, &pc).0, 0);
        let src = [128, 128, 128, 255];
        let tip = small.render_frame_rgba(&src, 1, 1, &p).unwrap();
        let unit = 360.0 / 1080.0 * 1.45;
        let inside = rgb(
            &tip,
            640,
            320 + (4.0 * unit) as usize,
            180 + (12.0 * unit) as usize,
        );
        assert!(inside[0] < 40, "arrow body {inside:?}");
        assert_eq!(rgb(&tip, 640, 310, 170), [128, 128, 128]);
    }

    #[test]
    fn ripple_radius_follows_output_resolution() {
        let _guard = gpu_lock();
        let mut p = plain();
        p.padding = 0.0;
        p.cursor_x = 0.5;
        p.cursor_y = 0.5;
        p.cursor_scale = 1.0;
        p.ripple_progress = Some(1.0 - 0.5f32.cbrt());
        let src = [128, 128, 128, 255];
        let mut small = GpuCompositor::new(640, 360).unwrap();
        let s = small.render_frame_rgba(&src, 1, 1, &p).unwrap();
        let r_small = (8.0 + 0.5 * 26.0) * 360.0 / 1080.0;
        assert!(rgb(&s, 640, 320 + r_small as usize, 180)[0] > 150);
        let mut big = GpuCompositor::new(1280, 720).unwrap();
        let b = big.render_frame_rgba(&src, 1, 1, &p).unwrap();
        assert!(rgb(&b, 1280, 640 + (2.0 * r_small) as usize, 360)[0] > 150);
        assert_eq!(
            rgb(&b, 1280, 640 + (3.0 * r_small) as usize, 360),
            [128, 128, 128]
        );
    }

    #[test]
    fn motion_blur_follows_speed_and_zoom_velocity() {
        let _guard = gpu_lock();
        assert_eq!(
            per_output_frame(1.5, 2.0, 60),
            2.0 * per_output_frame(1.5, 1.0, 60)
        );
        assert_eq!(per_output_frame(1.5, 0.5, 60), 0.0125);
        let mut comp = GpuCompositor::new(640, 360).unwrap();
        let src: Vec<u8> = (0..64 * 64)
            .flat_map(|i| {
                if (i % 64) / 4 % 2 == 0 {
                    [250, 250, 250, 255]
                } else {
                    [5, 5, 5, 255]
                }
            })
            .collect();
        let mut p = plain();
        p.padding = 0.0;
        p.scale = 2.0;
        let still = comp.render_frame_rgba(&src, 64, 64, &p).unwrap();
        p.vel_x_uv = per_output_frame(0.6, 2.0, 60);
        let panned = comp.render_frame_rgba(&src, 64, 64, &p).unwrap();
        assert_ne!(still, panned);
        p.vel_x_uv = 0.0;
        p.vel_scale = per_output_frame(6.0, 1.0, 60);
        let zooming = comp.render_frame_rgba(&src, 64, 64, &p).unwrap();
        assert_ne!(still, zooming);
        assert_eq!(rgb(&zooming, 640, 320, 180), rgb(&still, 640, 320, 180));
    }

    #[test]
    fn browser_bar_renders_above_video_with_dark_and_light_chrome() -> Result<()> {
        let _guard = gpu_lock();
        let mut compositor = GpuCompositor::new(640, 360)?;
        let mut p = plain();
        p.browser_bar = true;
        p.content_size = Some([600.0, 300.0]);
        let source = [120, 120, 120, 255];
        let dark = compositor.render_frame_rgba(&source, 1, 1, &p)?;
        assert_eq!(rgb(&dark, 640, 31, 30), [255, 95, 87]);
        assert_eq!(rgb(&dark, 640, 38, 30), [254, 188, 46]);
        assert_eq!(rgb(&dark, 640, 45, 30), [40, 200, 64]);
        assert_eq!(rgb(&dark, 640, 120, 30), [28, 28, 31]);
        assert_eq!(rgb(&dark, 640, 120, 50), source[..3]);
        p.color_a = [0.95; 3];
        let light = compositor.render_frame_rgba(&source, 1, 1, &p)?;
        assert_eq!(rgb(&light, 640, 120, 30), [235, 235, 239]);
        Ok(())
    }

    #[test]
    fn ping_pong_readback_preserves_each_frame_and_drains_in_submission_order() -> Result<()> {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(70, 40)?;
        let mut p = plain();
        p.padding = 0.0;
        let from = [[150, 0, 0, 255], [0, 150, 0, 255], [0, 0, 150, 255]];
        let mut received = Vec::new();
        comp.submit_frame_rgba(&from[0], 1, 1, &p)?;
        comp.submit_frame_rgba(&from[1], 1, 1, &p)?;
        assert!(comp.read_frame_rgba(&mut received)?);
        comp.submit_frame_rgba(&from[2], 1, 1, &p)?;
        assert!(comp.read_frame_rgba(&mut received)?);
        assert!(comp.read_frame_rgba(&mut received)?);
        assert!(!comp.read_frame_rgba(&mut received)?);
        assert_eq!(received.len(), 3 * 70 * 40 * 4);
        for (frame, expected) in received.as_chunks::<{ 70 * 40 * 4 }>().0.iter().zip(from) {
            assert_eq!(rgb(frame, 70, 35, 20), expected[..3]);
        }
        Ok(())
    }

    #[test]
    fn wgsl_shader_passes_strict_naga_validation_and_abi_check() {
        let src = include_str!("compositor.wgsl");
        let parsed = naga::front::wgsl::parse_str(src);
        assert!(parsed.is_ok(), "WGSL parse failed: {:?}", parsed.err());
        let Ok(module) = parsed else { return };
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        let validated = validator.validate(&module);
        assert!(
            validated.is_ok(),
            "WGSL validation failed: {:?}",
            validated.err()
        );
        let Ok(info) = validated else { return };
        assert_eq!(module.entry_points.len(), 2);
        assert_eq!(module.entry_points[0].name, "vs_main");
        assert_eq!(module.entry_points[1].name, "fs_main");

        let fs_info = info.get_entry_point(1);
        let mut bound_slots: Vec<u32> = Vec::new();
        for (handle, var) in module.global_variables.iter() {
            if let Some(binding) = &var.binding {
                assert_eq!(binding.group, 0);
                assert!(
                    !fs_info[handle].is_empty(),
                    "shader binding {} is declared but unused in fs_main",
                    binding.binding
                );
                bound_slots.push(binding.binding);
            }
        }
        bound_slots.sort_unstable();
        assert_eq!(bound_slots, vec![0, 1, 2, 3, 4, 5, 6, 7]);

        let uniforms_ty = module
            .types
            .iter()
            .find_map(|(_, ty)| (ty.name.as_deref() == Some("Uniforms")).then_some(&ty.inner));
        if let Some(naga::TypeInner::Struct { members, span }) = uniforms_ty {
            let bar = members
                .iter()
                .find(|member| member.name.as_deref() == Some("browser_bar_height"));
            assert_eq!(
                bar.map(|member| member.offset as usize),
                Some(std::mem::offset_of!(CompositorUniforms, browser_bar_height)),
            );
            let cap = members
                .iter()
                .find(|member| member.name.as_deref() == Some("caption_alpha"));
            assert_eq!(
                cap.map(|member| member.offset as usize),
                Some(std::mem::offset_of!(CompositorUniforms, caption_alpha)),
            );
            let aligned_wgsl = (*span as usize).div_ceil(16) * 16;
            assert_eq!(
                aligned_wgsl,
                std::mem::size_of::<CompositorUniforms>(),
                "WGSL Uniforms byte size must match Rust CompositorUniforms"
            );
        } else {
            unreachable!("Uniforms struct must exist in compositor.wgsl");
        }
    }

    #[test]
    fn ten_bit_gpu_compositor_outputs_rgba64le_and_image_backdrop() -> Result<()> {
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new_with_depth(320, 180, OutputBitDepth::Ten)?;
        assert_eq!(comp.output_bit_depth(), OutputBitDepth::Ten);
        let expected_len = 320 * 180 * 8;
        let bg = [40, 200, 90, 255];
        comp.set_backdrop_image(RgbaFrame {
            pixels: &bg,
            width: 1,
            height: 1,
        })?;
        let mut p = plain();
        p.padding = 40.0;
        p.backdrop_kind = BackdropKind::Image;
        p.backdrop_blur = 0.4;
        p.frame_tilt = 0.5;
        let out = comp.render_frame_rgba(&[120, 120, 120, 255], 1, 1, &p)?;
        assert_eq!(out.len(), expected_len);
        // Verify corner pixel in 16-bit rgba64le has green > red from the image backdrop
        let r = u16::from_le_bytes([out[0], out[1]]);
        let g = u16::from_le_bytes([out[2], out[3]]);
        assert!(
            g > r && g > 40_000,
            "expected green image backdrop, got r={r} g={g}"
        );
        Ok(())
    }

    #[test]
    fn caption_hud_and_cursor_shapes_render_on_gpu() -> Result<()> {
        use reaper_core::project::{CaptionWord, WebcamKeyframe};
        let _guard = gpu_lock();
        let mut comp = GpuCompositor::new(640, 360)?;
        let src = [100, 100, 100, 255];
        let mut p = plain();
        p.padding = 0.0;
        let base = comp.render_frame_rgba(&src, 1, 1, &p)?;

        let cue = CaptionCue {
            id: "cap-1".into(),
            start_ms: 0,
            end_ms: 2_000,
            text: "Reaper ten bit".into(),
            words: vec![
                CaptionWord {
                    word: "Reaper".into(),
                    start_ms: 0,
                    end_ms: 700,
                },
                CaptionWord {
                    word: "ten".into(),
                    start_ms: 700,
                    end_ms: 1300,
                },
                CaptionWord {
                    word: "bit".into(),
                    start_ms: 1300,
                    end_ms: 2000,
                },
            ],
        };
        p.caption = active_caption(std::slice::from_ref(&cue), 900.0);
        assert_eq!(p.caption.unwrap().active_word, Some(1));
        let with_cap = comp.render_frame_rgba(&src, 1, 1, &p)?;
        assert_ne!(with_cap, base);

        // Verify pointer, ibeam, and dot cursor shapes each render visible pixels
        p.caption = None;
        p.draw_cursor = true;
        p.cursor_x = 0.5;
        p.cursor_y = 0.5;
        for shape in [1u8, 2u8, 3u8] {
            p.cursor_shape = shape;
            let frame = comp.render_frame_rgba(&src, 1, 1, &p)?;
            assert_ne!(frame, base, "cursor shape {shape} must draw");
        }

        // Verify webcam layout morphs smoothly to fullscreen and hidden
        let cfg = WebcamConfig {
            enabled: true,
            keyframes: vec![
                WebcamKeyframe {
                    id: "kf-fs".into(),
                    start_ms: 0,
                    end_ms: 2_000,
                    mode: "fullscreen".into(),
                },
                WebcamKeyframe {
                    id: "kf-hide".into(),
                    start_ms: 3_000,
                    end_ms: 5_000,
                    mode: "hidden".into(),
                },
            ],
            ..Default::default()
        };
        let fs = webcam_layout_at(&cfg, 1_000.0, 1920.0, 1080.0, 1.0);
        assert!(fs.rect[2] > 1800.0 && fs.rect[3] > 1000.0);
        let hidden = webcam_layout_at(&cfg, 4_000.0, 1920.0, 1080.0, 1.0);
        assert!(hidden.opacity < 0.01);
        Ok(())
    }

    #[test]
    fn caption_presets_rasterize_at_any_size_without_panicking() -> Result<()> {
        let long = "x".repeat(400);
        for text in [
            "",
            "   ",
            "Hi",
            long.as_str(),
            "one two three four five six seven",
        ] {
            let cue = CaptionCue {
                id: "c".into(),
                start_ms: 0,
                end_ms: 1_000,
                text: text.into(),
                words: vec![],
            };
            for preset in ["pill", "karaoke", "outline", "minimal", "unknown"] {
                for font_px in [0, 1, 2, 3, 9, 28, 84] {
                    for max_width in [1, 64, 2_000] {
                        let (w, h, px) =
                            rasterize_caption_pill(&cue, Some(0), font_px, max_width, preset)?;
                        assert!(w >= 1 && w <= max_width.max(1) && h >= 2);
                        assert_eq!(px.len(), w as usize * h as usize * 4);
                        for rgba in px.as_chunks::<4>().0 {
                            assert!(
                                rgba[0] <= rgba[3] && rgba[1] <= rgba[3] && rgba[2] <= rgba[3],
                                "{preset} pixel is not premultiplied: {rgba:?}"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
