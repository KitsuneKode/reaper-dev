//! Quick-Annotate: a native Liquid Glass window that marks up one screenshot and hands it
//! back at full resolution, with editable marks above a redacted image.

use crate::bridge_client::{runtime_dir, BridgeClient};
use crate::glass::{self, GlassTheme, Rgba};
use crate::hypr;
use crate::icons::{Icon, IconView};
use crate::mark_spec::SPEC;
use crate::pins_tray;
use crate::provenance::{self, Source};
use crate::sfx::{self, Sound};
use anyhow::{anyhow, bail, Context as _, Result};
use gtk4::accessible::Property as A11y;
use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::pango;
use gtk4::prelude::*;
use gtk4::{
    cairo, gdk, gio, glib, Align, Application, ApplicationWindow, Box as GtkBox, Button,
    DrawingArea, EventControllerKey, EventControllerMotion, EventControllerScroll,
    EventControllerScrollFlags, EventSequenceState, GestureClick, GestureDrag, Label, Orientation,
    Overlay, Popover, PositionType, PropagationPhase, Revealer, RevealerTransitionType, TextView,
    WindowHandle, WrapMode,
};
use reaper_core::project::{
    load_project, save_project_cas_with, AnnotationItem, AnnotationPoint, ReaperProject, SaveError,
    ScreenshotProject,
};
use std::cell::{Cell, RefCell};
use std::f64::consts::TAU;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_W: f64 = 1240.0;
const MAX_H: f64 = 820.0;
const MIN_W: f64 = 560.0;
const MIN_H: f64 = 380.0;
const SCREEN_SHARE: f64 = 0.82;
const PAD: f64 = 12.0;
const TOOLBAR_H: f64 = 46.0;
const TOPBAR_H: f64 = 44.0;
const WELL_RADIUS: f64 = 10.0;
/// How long the preview waits after the last resize, zoom or pan tick before it repaints
/// the picture at full quality.
const SETTLE: Duration = Duration::from_millis(120);
const HISTORY_CAP: usize = 200;
/// Arrow-key nudges of one mark that follow each other this closely are one undo step.
const NUDGE_BURST: Duration = Duration::from_millis(500);
/// How long a hint stays in the status pill after it changes.
const HINT_MS: u64 = 2600;

/// The mark colours the toolbar offers, in shortcut order: the studio's (`MARK_SPEC.colors`).
pub const SWATCHES: [(&str, Rgba); 6] = [
    ("Amber", Rgba::rgb8(0xf5, 0xa5, 0x24, 1.0)),
    ("Red", Rgba::rgb8(0xff, 0x45, 0x3a, 1.0)),
    ("Green", Rgba::rgb8(0x7f, 0xbf, 0x7a, 1.0)),
    ("Iris", Rgba::rgb8(0x9d, 0x8c, 0xf0, 1.0)),
    ("Black", Rgba::rgb8(0x0a, 0x0a, 0x0a, 1.0)),
    ("White", Rgba::rgb8(0xff, 0xff, 0xff, 1.0)),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Arrow,
    Line,
    Rect,
    Ellipse,
    Pen,
    Marker,
    Highlight,
    Spotlight,
    Redact,
    Text,
    Step,
    Image,
    Crop,
}

impl Tool {
    pub const ALL: [Tool; 14] = [
        Tool::Select,
        Tool::Arrow,
        Tool::Line,
        Tool::Rect,
        Tool::Ellipse,
        Tool::Pen,
        Tool::Marker,
        Tool::Highlight,
        Tool::Spotlight,
        Tool::Redact,
        Tool::Text,
        Tool::Step,
        Tool::Image,
        Tool::Crop,
    ];

    pub fn from_key(key: char) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.key() == key)
    }

    /// The single letter that picks the tool.
    pub fn key(self) -> char {
        match self {
            Self::Select => 'v',
            Self::Arrow => 'a',
            Self::Line => 'd',
            Self::Rect => 'r',
            Self::Ellipse => 'o',
            Self::Pen => 'p',
            Self::Marker => 'm',
            Self::Highlight => 'h',
            Self::Spotlight => 'l',
            Self::Redact => 'b',
            Self::Text => 't',
            Self::Step => 'n',
            Self::Image => 'i',
            Self::Crop => 'c',
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::Select => Icon::Pointer,
            Self::Arrow => Icon::Arrow,
            Self::Line => Icon::Line,
            Self::Rect => Icon::Rect,
            Self::Ellipse => Icon::Ellipse,
            Self::Pen => Icon::Pen,
            Self::Marker => Icon::Marker,
            Self::Highlight => Icon::Highlight,
            Self::Spotlight => Icon::Spotlight,
            Self::Redact => Icon::Blur,
            Self::Text => Icon::Text,
            Self::Step => Icon::Step,
            Self::Image => Icon::Image,
            Self::Crop => Icon::Crop,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Arrow => "Arrow",
            Self::Line => "Line",
            Self::Rect => "Rectangle",
            Self::Ellipse => "Ellipse",
            Self::Pen => "Pen",
            Self::Marker => "Marker",
            Self::Highlight => "Highlight",
            Self::Spotlight => "Spotlight",
            Self::Redact => "Redact",
            Self::Text => "Text",
            Self::Step => "Step",
            Self::Image => "Image",
            Self::Crop => "Crop",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Select => "Select  V",
            Self::Arrow => "Arrow  A",
            Self::Line => "Line  D",
            Self::Rect => "Rectangle  R",
            Self::Ellipse => "Ellipse  O",
            Self::Pen => "Pen  P",
            Self::Marker => "Marker  M",
            Self::Highlight => "Highlight  H",
            Self::Spotlight => "Spotlight  L",
            Self::Redact => "Redact  B",
            Self::Text => "Text  T",
            Self::Step => "Step  N",
            Self::Image => "Image  I",
            Self::Crop => "Crop  C",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Select => "Click an item to move · Del to remove",
            Self::Arrow => "Drag to draw · Hold Shift to snap to 45°",
            Self::Line => "Drag to draw · Hold Shift to snap to 45°",
            Self::Rect => "Drag to draw · Hold Shift for a square",
            Self::Ellipse => "Drag to draw · Hold Shift for a circle",
            Self::Pen => "Drag to draw freehand",
            Self::Marker => "Drag to mark freehand, like a highlighter",
            Self::Highlight => "Drag across what matters",
            Self::Spotlight => "Drag around what matters · the rest dims",
            Self::Redact => "Drag over anything private · gone for good on export",
            Self::Text => "Click to add text · Double-click to edit",
            Self::Step => "Click to drop the next number",
            Self::Image => "Pick a picture to place · Ctrl+V pastes one",
            Self::Crop => "Drag the frame, then Enter · Shift+C cycles the aspect",
        }
    }

    /// What the status pill says when the tool is picked: its name, its key, what it does.
    pub fn status(self) -> &'static str {
        match self {
            Self::Select => "Select · V   Click an item to move · Del to remove",
            Self::Arrow => "Arrow · A   Drag to draw · Shift snaps to 45°",
            Self::Line => "Line · D   Drag to draw · Shift snaps to 45°",
            Self::Rect => "Rectangle · R   Drag to draw · Shift for a square",
            Self::Ellipse => "Ellipse · O   Drag to draw · Shift for a circle",
            Self::Pen => "Pen · P   Drag to draw freehand",
            Self::Marker => "Marker · M   Drag to mark, like a highlighter",
            Self::Highlight => "Highlight · H   Drag across what matters",
            Self::Spotlight => "Spotlight · L   Drag around what matters",
            Self::Redact => "Redact · B   Gone for good on export",
            Self::Text => "Text · T   Click to add · Double-click to edit",
            Self::Step => "Step · N   Click to drop the next number",
            Self::Image => "Image · I   Pick a picture · Ctrl+V pastes one",
            Self::Crop => "Crop · C   Drag, then Enter · Shift+C cycles the aspect",
        }
    }

    fn cursor(self) -> &'static str {
        match self {
            Self::Select => "default",
            Self::Text => "text",
            Self::Step => "cell",
            Self::Image => "default",
            _ => "crosshair",
        }
    }

    /// Placed with a click rather than dragged out.
    fn is_click(self) -> bool {
        matches!(self, Self::Text | Self::Step)
    }

    /// Shape tools select what you just drew so you can resize, recolor, or nudge it right away;
    /// when tool-lock (`Q`) is toggled off, they also return to Select after drawing.
    pub fn auto_selects(self) -> bool {
        matches!(
            self,
            Self::Arrow
                | Self::Line
                | Self::Rect
                | Self::Ellipse
                | Self::Highlight
                | Self::Spotlight
                | Self::Redact
        )
    }

    pub fn picks(self, shape: &Shape) -> bool {
        match self {
            Self::Select => true,
            Self::Text => matches!(shape, Shape::Text { .. }),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Redact {
    #[default]
    Pixelate,
    Blur,
    Solid,
}

impl Redact {
    pub const ALL: [Redact; 3] = [Redact::Pixelate, Redact::Blur, Redact::Solid];

    pub fn label(self) -> &'static str {
        match self {
            Self::Pixelate => "Pixelate",
            Self::Blur => "Blur",
            Self::Solid => "Solid",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Self::Pixelate => "Mosaic blocks no glyph survives",
            Self::Blur => "A heavy frosted blur",
            Self::Solid => "An opaque black bar",
        }
    }
}

/// The three label faces the Text tool offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TextFont {
    #[default]
    Sans,
    Display,
    Mono,
}

impl TextFont {
    pub const ALL: [TextFont; 3] = [TextFont::Sans, TextFont::Display, TextFont::Mono];

    fn face(self) -> &'static crate::mark_spec::Face {
        let faces = &SPEC.text.faces;
        match self {
            Self::Sans => &faces.sans,
            Self::Display => &faces.display,
            Self::Mono => &faces.mono,
        }
    }

    pub fn family(self) -> String {
        pango_family(if self.face().mono {
            &SPEC.mono_family
        } else {
            &SPEC.font_family
        })
    }

    #[cfg(test)]
    pub fn primary(self) -> &'static str {
        let stack = if self.face().mono {
            &SPEC.mono_family
        } else {
            &SPEC.font_family
        };
        stack
            .split(',')
            .next()
            .map_or("", |f| f.trim().trim_matches('"'))
    }

    pub fn label(self) -> &'static str {
        self.face().label.as_str()
    }

    pub fn weight(self) -> pango::Weight {
        pango_weight(self.face().weight)
    }

    pub fn tracking(self) -> f64 {
        self.face().tracking
    }

    pub fn description(self, px: f64) -> pango::FontDescription {
        let mut d = pango::FontDescription::new();
        d.set_family(&self.family());
        d.set_weight(self.weight());
        d.set_absolute_size(px * f64::from(pango::SCALE));
        d
    }

    fn css(self) -> &'static str {
        match self {
            Self::Sans => "qa-font-sans",
            Self::Display => "qa-font-display",
            Self::Mono => "qa-font-mono",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Size {
    Small,
    #[default]
    Medium,
    Large,
}

impl Size {
    pub fn next(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium => Self::Large,
            Self::Large => Self::Small,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Small => Self::Small,
            Self::Medium => Self::Small,
            Self::Large => Self::Medium,
        }
    }

    pub fn step_up(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium => Self::Large,
            Self::Large => Self::Large,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "S",
            Self::Medium => "M",
            Self::Large => "L",
        }
    }

    /// The studio's `stroke_width` for this size: thin, regular, bold.
    pub fn stroke_width(self) -> f64 {
        let w = &SPEC.stroke_widths;
        match self {
            Self::Small => w.thin,
            Self::Medium => w.regular,
            Self::Large => w.bold,
        }
    }

    /// The size a studio `stroke_width` stands for, the way the studio reads it.
    pub fn from_stroke_width(width: f64) -> Self {
        let w = &SPEC.stroke_widths;
        if width <= w.thin {
            Self::Small
        } else if width >= w.bold {
            Self::Large
        } else {
            Self::Medium
        }
    }

    fn stroke(self) -> f64 {
        self.stroke_width() * SPEC.stroke_per_width
    }

    /// How much text and step badges scale their whole box.
    pub fn scale(self) -> f64 {
        let k = &SPEC.sizes;
        match self {
            Self::Small => k.thin,
            Self::Medium => k.regular,
            Self::Large => k.bold,
        }
    }
}

/// A CSS font stack as a Pango family list.
fn pango_family(css: &str) -> String {
    css.split(',')
        .map(|f| f.trim().trim_matches('"'))
        .filter(|f| !matches!(*f, "ui-sans-serif" | "system-ui" | "ui-monospace"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn pango_weight(weight: i32) -> pango::Weight {
    match weight {
        ..=450 => pango::Weight::Normal,
        451..=550 => pango::Weight::Medium,
        551..=650 => pango::Weight::Semibold,
        651..=750 => pango::Weight::Bold,
        751..=850 => pango::Weight::Ultrabold,
        _ => pango::Weight::Heavy,
    }
}

/// A rectangle in image pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Area {
    pub fn between(a: (f64, f64), b: (f64, f64)) -> Self {
        Self {
            x: a.0.min(b.0),
            y: a.1.min(b.1),
            w: (a.0 - b.0).abs(),
            h: (a.1 - b.1).abs(),
        }
    }

    pub fn full(width: i32, height: i32) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            w: f64::from(width),
            h: f64::from(height),
        }
    }

    pub fn bbox(points: &[(f64, f64)]) -> Option<Self> {
        let first = *points.first()?;
        let (lo, hi) = points.iter().fold((first, first), |(lo, hi), p| {
            (
                (lo.0.min(p.0), lo.1.min(p.1)),
                (hi.0.max(p.0), hi.1.max(p.1)),
            )
        });
        Some(Self::between(lo, hi))
    }

    pub fn intersect(self, other: Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w).min(other.x + other.w);
        let y1 = (self.y + self.h).min(other.y + other.h);
        Self {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
        }
    }

    pub fn inflate(self, d: f64) -> Self {
        Self {
            x: self.x - d,
            y: self.y - d,
            w: self.w + 2.0 * d,
            h: self.h + 2.0 * d,
        }
    }

    pub fn contains(self, (px, py): (f64, f64), pad: f64) -> bool {
        px >= self.x - pad
            && px <= self.x + self.w + pad
            && py >= self.y - pad
            && py <= self.y + self.h + pad
    }

    pub fn corner(self, i: u8) -> (f64, f64) {
        (
            if i & 1 == 0 { self.x } else { self.x + self.w },
            if i & 2 == 0 { self.y } else { self.y + self.h },
        )
    }

    /// Whole pixels covering this area inside a `width`×`height` image, as `[x, y, w, h]`.
    pub fn pixels(self, width: i32, height: i32) -> Option<[i32; 4]> {
        let x0 = (self.x.floor() as i32).clamp(0, width);
        let y0 = (self.y.floor() as i32).clamp(0, height);
        let x1 = ((self.x + self.w).ceil() as i32).clamp(0, width);
        let y1 = ((self.y + self.h).ceil() as i32).clamp(0, height);
        (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
    }
}

pub fn constrain(tool: Tool, a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    match tool {
        Tool::Arrow | Tool::Line => {
            let step = std::f64::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            let len = dx.hypot(dy);
            let clean = |v: f64| if v.abs() < 1e-12 { 0.0 } else { v };
            (
                a.0 + len * clean(angle.cos()),
                a.1 + len * clean(angle.sin()),
            )
        }
        Tool::Rect | Tool::Ellipse => {
            let side = dx.abs().max(dy.abs());
            (a.0 + side.copysign(dx), a.1 + side.copysign(dy))
        }
        _ => b,
    }
}

fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let len2 = vx * vx + vy * vy;
    let t = if len2 <= f64::EPSILON {
        0.0
    } else {
        (((p.0 - a.0) * vx + (p.1 - a.1) * vy) / len2).clamp(0.0, 1.0)
    };
    (p.0 - a.0 - t * vx).hypot(p.1 - a.1 - t * vy)
}

fn polyline_distance(p: (f64, f64), points: &[(f64, f64)]) -> f64 {
    match points {
        [] => f64::INFINITY,
        [only] => (p.0 - only.0).hypot(p.1 - only.1),
        _ => points
            .windows(2)
            .map(|w| segment_distance(p, w[0], w[1]))
            .fold(f64::INFINITY, f64::min),
    }
}

fn path_length(points: &[(f64, f64)]) -> f64 {
    points
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

fn rect_edge_distance((px, py): (f64, f64), a: Area) -> f64 {
    let dx = (a.x - px).max(px - (a.x + a.w)).max(0.0);
    let dy = (a.y - py).max(py - (a.y + a.h)).max(0.0);
    if dx > 0.0 || dy > 0.0 {
        dx.hypot(dy)
    } else {
        (px - a.x)
            .min(a.x + a.w - px)
            .min(py - a.y)
            .min(a.y + a.h - py)
    }
}

fn ellipse_edge_distance(p: (f64, f64), a: Area) -> (f64, bool) {
    let (rx, ry) = (a.w * 0.5, a.h * 0.5);
    if rx < 0.5 || ry < 0.5 {
        return (rect_edge_distance(p, a), false);
    }
    let (dx, dy) = (p.0 - (a.x + rx), p.1 - (a.y + ry));
    let k = ((dx / rx).powi(2) + (dy / ry).powi(2)).sqrt();
    if k < 1e-9 {
        return (rx.min(ry), true);
    }
    (dx.hypot(dy) * (1.0 - 1.0 / k).abs(), k <= 1.0)
}

/// A picture placed on the shot, shared between undo steps: equal only to itself.
#[derive(Clone)]
pub struct Inserted(pub Arc<Image>);

impl PartialEq for Inserted {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Inserted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Inserted({}×{})", self.0.width, self.0.height)
    }
}

impl Inserted {
    /// Width over height.
    pub fn aspect(&self) -> f64 {
        f64::from(self.0.width.max(1)) / f64::from(self.0.height.max(1))
    }
}

/// The box from `fixed` toward `p` with width/height `ratio`, as large as the drag reaches
/// along either axis and shrunk to stay inside `bounds` (when given) without losing the ratio.
pub fn aspect_area(fixed: (f64, f64), p: (f64, f64), ratio: f64, bounds: Option<Area>) -> Area {
    let ratio = ratio.max(1e-6);
    let (dx, dy) = (p.0 - fixed.0, p.1 - fixed.1);
    let (mut w, mut h) = (dx.abs(), dy.abs());
    if w / ratio >= h {
        h = w / ratio;
    } else {
        w = h * ratio;
    }
    if let Some(b) = bounds {
        let room_x = if dx < 0.0 {
            fixed.0 - b.x
        } else {
            b.x + b.w - fixed.0
        };
        let room_y = if dy < 0.0 {
            fixed.1 - b.y
        } else {
            b.y + b.h - fixed.1
        };
        let k = 1.0_f64
            .min(if w > 0.0 { room_x.max(0.0) / w } else { 1.0 })
            .min(if h > 0.0 { room_y.max(0.0) / h } else { 1.0 });
        w *= k;
        h *= k;
    }
    Area::between(fixed, (fixed.0 + w.copysign(dx), fixed.1 + h.copysign(dy)))
}

/// The largest box of `ratio` centred inside `within`.
pub fn centered_aspect(within: Area, ratio: f64) -> Area {
    let ratio = ratio.max(1e-6);
    let (w, h) = if within.w / within.h.max(1e-6) > ratio {
        (within.h * ratio, within.h)
    } else {
        (within.w, within.w / ratio)
    };
    Area {
        x: within.x + (within.w - w) * 0.5,
        y: within.y + (within.h - h) * 0.5,
        w,
        h,
    }
}

/// The crop frame's shape while Crop is the tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CropAspect {
    #[default]
    Free,
    Square,
    FourThree,
    ThreeTwo,
    Wide,
    Tall,
}

impl CropAspect {
    pub const ALL: [Self; 6] = [
        Self::Free,
        Self::Square,
        Self::FourThree,
        Self::ThreeTwo,
        Self::Wide,
        Self::Tall,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Square => "1:1",
            Self::FourThree => "4:3",
            Self::ThreeTwo => "3:2",
            Self::Wide => "16:9",
            Self::Tall => "9:16",
        }
    }

    /// Width over height, or none for a free frame.
    pub fn ratio(self) -> Option<f64> {
        match self {
            Self::Free => None,
            Self::Square => Some(1.0),
            Self::FourThree => Some(4.0 / 3.0),
            Self::ThreeTwo => Some(3.0 / 2.0),
            Self::Wide => Some(16.0 / 9.0),
            Self::Tall => Some(9.0 / 16.0),
        }
    }

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|a| *a == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// The marker's width, in units, for each size: a broad nib, three times a pen's.
const MARKER_WIDTHS: [f64; 3] = [12.0, 18.0, 26.0];
/// The most points a freehand stroke keeps after smoothing.
pub const MAX_STROKE_POINTS: usize = 400;
/// How far the drawing point trails the pointer, in screen pixels: a lazy brush that irons
/// out hand tremor without lagging behind a deliberate stroke.
const LAZY_RADIUS: f64 = 2.5;
/// How far, in screen pixels, a kept stroke may stray from the drawn one.
const STROKE_TOLERANCE: f64 = 0.5;

fn marker_width(size: Size) -> f64 {
    match size {
        Size::Small => MARKER_WIDTHS[0],
        Size::Medium => MARKER_WIDTHS[1],
        Size::Large => MARKER_WIDTHS[2],
    }
}

/// The lazy brush: the drawn point moves toward `raw` only once the pointer is more than
/// `radius` away, and then by just the excess.
pub fn lazy_follow(brush: (f64, f64), raw: (f64, f64), radius: f64) -> (f64, f64) {
    let (dx, dy) = (raw.0 - brush.0, raw.1 - brush.1);
    let d = dx.hypot(dy);
    if d <= radius || d <= f64::EPSILON {
        return brush;
    }
    let k = (d - radius) / d;
    (brush.0 + dx * k, brush.1 + dy * k)
}

fn rdp(points: &[(f64, f64)], epsilon: f64, out: &mut Vec<(f64, f64)>) {
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
        return;
    };
    let mut far = (0, 0.0);
    for (i, p) in points.iter().enumerate().take(points.len() - 1).skip(1) {
        let d = segment_distance(*p, first, last);
        if d > far.1 {
            far = (i, d);
        }
    }
    if far.1 > epsilon {
        rdp(&points[..=far.0], epsilon, out);
        out.pop();
        rdp(&points[far.0..], epsilon, out);
    } else {
        out.push(first);
        out.push(last);
    }
}

/// A freehand stroke as it is kept: a light weighted average over its interior points
/// (endpoints stay put), then the fewest points within `epsilon` of that path, at most
/// `MAX_STROKE_POINTS`. The studio and Cairo both draw these points, so both see the same
/// smooth line.
pub fn smooth_stroke(points: &[(f64, f64)], epsilon: f64) -> Vec<(f64, f64)> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let n = points.len();
    let weights = [1.0, 2.0, 3.0, 2.0, 1.0];
    let averaged: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            if i == 0 || i == n - 1 {
                return points[i];
            }
            let (mut sx, mut sy, mut sw) = (0.0, 0.0, 0.0);
            for (k, w) in weights.iter().enumerate() {
                let j = i as isize + k as isize - 2;
                if let Some(p) = usize::try_from(j).ok().and_then(|j| points.get(j)) {
                    sx += p.0 * w;
                    sy += p.1 * w;
                    sw += w;
                }
            }
            (sx / sw, sy / sw)
        })
        .collect();
    let mut epsilon = epsilon.max(1e-3);
    loop {
        let mut out = Vec::with_capacity(n.min(MAX_STROKE_POINTS));
        rdp(&averaged, epsilon, &mut out);
        if out.len() <= MAX_STROKE_POINTS {
            return out;
        }
        epsilon *= 1.5;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Corner(u8),
    From,
    To,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Edge,
    Inside,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Restyle {
    Color(Rgba),
    Size(Size),
    Font(TextFont),
    Pill(bool),
    Redact(Redact),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Arrow {
        from: (f64, f64),
        to: (f64, f64),
    },
    /// A plain stroke from `from` to `to`; saved as a two-point pen, which the studio draws
    /// the same way.
    Line {
        from: (f64, f64),
        to: (f64, f64),
    },
    Rect(Area),
    Ellipse(Area),
    Highlight(Area),
    /// Dims everything outside the area.
    Spotlight(Area),
    Pen(Vec<(f64, f64)>),
    /// A wide translucent freehand stroke. Quick Annotate only: burned into the base on save.
    Marker(Vec<(f64, f64)>),
    /// A placed picture filling `area`. Quick Annotate only: burned into the base on save.
    Image {
        area: Area,
        pixels: Inserted,
    },
    Redact {
        area: Area,
        style: Redact,
    },
    Text {
        at: (f64, f64),
        text: String,
        font: TextFont,
        pill: bool,
    },
    /// A numbered callout badge centred on `at`.
    Step {
        at: (f64, f64),
        n: u32,
    },
}

impl Shape {
    /// The shape a drag from `a` to `b` draws with `tool`; Text, Step and Crop aren't dragged.
    pub fn dragged(tool: Tool, a: (f64, f64), b: (f64, f64), redact: Redact) -> Option<Self> {
        match tool {
            Tool::Arrow => Some(Self::Arrow { from: a, to: b }),
            Tool::Line => Some(Self::Line { from: a, to: b }),
            Tool::Rect => Some(Self::Rect(Area::between(a, b))),
            Tool::Ellipse => Some(Self::Ellipse(Area::between(a, b))),
            Tool::Highlight => Some(Self::Highlight(Area::between(a, b))),
            Tool::Spotlight => Some(Self::Spotlight(Area::between(a, b))),
            Tool::Pen => Some(Self::Pen(if a == b { vec![a] } else { vec![a, b] })),
            Tool::Marker => Some(Self::Marker(if a == b { vec![a] } else { vec![a, b] })),
            Tool::Redact => Some(Self::Redact {
                area: Area::between(a, b),
                style: redact,
            }),
            Tool::Select | Tool::Text | Tool::Step | Tool::Image | Tool::Crop => None,
        }
    }

    /// Whether the shape is bigger than an accidental click (`min` image pixels).
    pub fn is_meaningful(&self, min: f64) -> bool {
        match self {
            Self::Arrow { from, to } | Self::Line { from, to } => {
                (to.0 - from.0).hypot(to.1 - from.1) >= min
            }
            Self::Rect(a)
            | Self::Ellipse(a)
            | Self::Highlight(a)
            | Self::Spotlight(a)
            | Self::Image { area: a, .. }
            | Self::Redact { area: a, .. } => a.w >= min && a.h >= min,
            Self::Pen(points) | Self::Marker(points) => path_length(points) >= min,
            Self::Text { text, .. } => !text.trim().is_empty(),
            Self::Step { .. } => true,
        }
    }

    pub fn translate(&mut self, dx: f64, dy: f64) {
        let shift = |p: &mut (f64, f64)| {
            p.0 += dx;
            p.1 += dy;
        };
        match self {
            Self::Arrow { from, to } | Self::Line { from, to } => {
                shift(from);
                shift(to);
            }
            Self::Rect(a)
            | Self::Ellipse(a)
            | Self::Highlight(a)
            | Self::Spotlight(a)
            | Self::Image { area: a, .. }
            | Self::Redact { area: a, .. } => {
                a.x += dx;
                a.y += dy;
            }
            Self::Pen(points) | Self::Marker(points) => points.iter_mut().for_each(shift),
            Self::Text { at, .. } | Self::Step { at, .. } => shift(at),
        }
    }

    pub fn reshaped(&self, handle: Handle, p: (f64, f64), shift: bool) -> Self {
        let mut out = self.clone();
        match (&mut out, handle) {
            (Self::Arrow { from, to } | Self::Line { from, to }, Handle::From) => {
                *from = if shift {
                    constrain(Tool::Arrow, *to, p)
                } else {
                    p
                };
            }
            (Self::Arrow { from, to } | Self::Line { from, to }, Handle::To) => {
                *to = if shift {
                    constrain(Tool::Arrow, *from, p)
                } else {
                    p
                };
            }
            (Self::Image { area, pixels }, Handle::Corner(i)) => {
                let fixed = area.corner(i ^ 3);
                *area = if shift {
                    Area::between(fixed, p)
                } else {
                    aspect_area(fixed, p, pixels.aspect(), None)
                };
            }
            (Self::Rect(a) | Self::Ellipse(a), Handle::Corner(i)) => {
                let fixed = a.corner(i ^ 3);
                let p = if shift {
                    constrain(Tool::Rect, fixed, p)
                } else {
                    p
                };
                *a = Area::between(fixed, p);
            }
            (
                Self::Highlight(a) | Self::Spotlight(a) | Self::Redact { area: a, .. },
                Handle::Corner(i),
            ) => {
                *a = Area::between(a.corner(i ^ 3), p);
            }
            (Self::Pen(points) | Self::Marker(points), Handle::Corner(i)) => {
                if let Some(old) = Area::bbox(points) {
                    let new = Area::between(old.corner(i ^ 3), p);
                    let map = |v: f64, o: f64, ow: f64, n: f64, nw: f64| {
                        if ow > f64::EPSILON {
                            n + (v - o) / ow * nw
                        } else {
                            n
                        }
                    };
                    for q in points.iter_mut() {
                        *q = (
                            map(q.0, old.x, old.w, new.x, new.w),
                            map(q.1, old.y, old.h, new.y, new.h),
                        );
                    }
                }
            }
            _ => {}
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub shape: Shape,
    pub color: Rgba,
    pub size: Size,
}

impl Mark {
    fn width(&self, unit: f64) -> f64 {
        match self.shape {
            Shape::Marker(_) => marker_width(self.size) * unit,
            _ => self.size.stroke() * unit,
        }
    }

    /// Drawn into the base on save rather than kept as a studio mark.
    pub fn is_burned(&self) -> bool {
        matches!(self.shape, Shape::Marker(_) | Shape::Image { .. })
    }

    pub fn bounds(&self, unit: f64) -> Area {
        let w = self.width(unit);
        match &self.shape {
            Shape::Arrow { from, to } => Area::between(*from, *to).inflate(w * 2.2),
            Shape::Line { from, to } => Area::between(*from, *to).inflate(w * 0.5),
            Shape::Rect(a) | Shape::Ellipse(a) => a.inflate(w * 0.5),
            Shape::Highlight(a)
            | Shape::Spotlight(a)
            | Shape::Image { area: a, .. }
            | Shape::Redact { area: a, .. } => *a,
            Shape::Pen(points) | Shape::Marker(points) => Area::bbox(points)
                .unwrap_or(Area {
                    x: 0.0,
                    y: 0.0,
                    w: 0.0,
                    h: 0.0,
                })
                .inflate(w * 0.5),
            Shape::Text {
                at,
                text,
                font,
                pill,
            } => text_bounds(*at, text, *font, *pill, self.size, unit),
            Shape::Step { at, .. } => {
                let r = step_radius(self.size, unit);
                Area {
                    x: at.0 - r,
                    y: at.1 - r,
                    w: 2.0 * r,
                    h: 2.0 * r,
                }
            }
        }
    }

    pub fn hit(&self, p: (f64, f64), unit: f64, tol: f64) -> Option<Hit> {
        let w = self.width(unit);
        let edge = |near: bool| near.then_some(Hit::Edge);
        match &self.shape {
            Shape::Arrow { from, to } => edge(segment_distance(p, *from, *to) <= w * 1.2 + tol),
            Shape::Line { from, to } => edge(segment_distance(p, *from, *to) <= w * 0.5 + tol),
            Shape::Pen(points) | Shape::Marker(points) => {
                edge(polyline_distance(p, points) <= w * 0.5 + tol)
            }
            Shape::Rect(a) => {
                if rect_edge_distance(p, *a) <= w * 0.5 + tol {
                    Some(Hit::Edge)
                } else {
                    a.contains(p, 0.0).then_some(Hit::Inside)
                }
            }
            Shape::Ellipse(a) => {
                let (d, inside) = ellipse_edge_distance(p, *a);
                if d <= w * 0.5 + tol {
                    Some(Hit::Edge)
                } else {
                    inside.then_some(Hit::Inside)
                }
            }
            Shape::Highlight(a) | Shape::Image { area: a, .. } | Shape::Redact { area: a, .. } => {
                edge(a.contains(p, tol))
            }
            Shape::Spotlight(a) => edge(rect_edge_distance(p, *a).abs() <= w * 0.5 + tol),
            Shape::Text { .. } => edge(self.bounds(unit).contains(p, tol)),
            Shape::Step { at, .. } => {
                edge((p.0 - at.0).hypot(p.1 - at.1) <= step_radius(self.size, unit) + tol)
            }
        }
    }

    pub fn handles(&self) -> Vec<(Handle, (f64, f64))> {
        let corners = |a: Area| (0..4u8).map(|i| (Handle::Corner(i), a.corner(i))).collect();
        match &self.shape {
            Shape::Arrow { from, to } | Shape::Line { from, to } => {
                vec![(Handle::From, *from), (Handle::To, *to)]
            }
            Shape::Rect(a)
            | Shape::Ellipse(a)
            | Shape::Highlight(a)
            | Shape::Spotlight(a)
            | Shape::Image { area: a, .. }
            | Shape::Redact { area: a, .. } => corners(*a),
            Shape::Pen(points) | Shape::Marker(points) => Area::bbox(points)
                .filter(|a| a.w > 1.0 && a.h > 1.0)
                .map_or_else(Vec::new, corners),
            Shape::Text { .. } | Shape::Step { .. } => Vec::new(),
        }
    }

    pub fn restyle(&mut self, style: Restyle) {
        match (style, &mut self.shape) {
            (Restyle::Color(_) | Restyle::Size(_), Shape::Redact { .. } | Shape::Image { .. }) => {}
            (Restyle::Color(c), _) => self.color = c,
            (Restyle::Size(s), _) => self.size = s,
            (Restyle::Font(f), Shape::Text { font, .. }) => *font = f,
            (Restyle::Pill(on), Shape::Text { pill, .. }) => *pill = on,
            (Restyle::Redact(r), Shape::Redact { style, .. }) => *style = r,
            _ => {}
        }
    }
}

#[cfg(test)]
pub fn hit_test(marks: &[Mark], p: (f64, f64), unit: f64, tol: f64) -> Option<usize> {
    hit_test_by(marks, p, unit, tol, |_| true)
}

pub fn hit_test_by(
    marks: &[Mark],
    p: (f64, f64),
    unit: f64,
    tol: f64,
    keep: impl Fn(&Mark) -> bool,
) -> Option<usize> {
    let mut inside: Option<(usize, f64)> = None;
    for (i, mark) in marks.iter().enumerate().rev() {
        if !keep(mark) {
            continue;
        }
        match mark.hit(p, unit, tol) {
            Some(Hit::Edge) => return Some(i),
            Some(Hit::Inside) => {
                let b = mark.bounds(unit);
                let size = b.w * b.h;
                if inside.is_none_or(|(_, best)| size < best) {
                    inside = Some((i, size));
                }
            }
            None => {}
        }
    }
    inside.map(|(i, _)| i)
}

/// Everything the export depends on: the marks in drawing order and the crop.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub marks: Vec<Mark>,
    pub crop: Option<Area>,
}

impl Snapshot {
    /// The number the next step badge gets: one past the highest so far.
    pub fn next_step(&self) -> u32 {
        self.marks
            .iter()
            .filter_map(|m| match m.shape {
                Shape::Step { n, .. } => Some(n),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// This snapshot with a still-pending crop frame applied, so every export (Copy, Save,
    /// Pin, OCR, Enter) uses what the user sees framed, clipped to the current `view`.
    pub fn with_pending(&self, pending: Option<Area>, view: Area) -> Snapshot {
        let mut out = self.clone();
        if let Some(c) = pending.map(|c| c.intersect(view)) {
            if c.w >= 2.0 && c.h >= 2.0 {
                out.crop = Some(c);
            }
        }
        out
    }

    pub fn redactions(&self) -> Vec<(Area, Redact)> {
        redactions_of(self.marks.iter())
    }
}

fn redactions_of<'a>(marks: impl Iterator<Item = &'a Mark>) -> Vec<(Area, Redact)> {
    marks
        .filter_map(|m| match m.shape {
            Shape::Redact { area, style } => Some((area, style)),
            _ => None,
        })
        .collect()
}

/// Snapshot-based undo / redo over every committed edit.
#[derive(Debug, Default)]
pub struct History {
    now: Snapshot,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The mark the last nudge moved and when, while that nudge's undo step is still on top.
    nudge_burst: Option<(usize, Instant)>,
}

impl History {
    pub fn current(&self) -> &Snapshot {
        &self.now
    }

    fn commit(&mut self, edit: impl FnOnce(&mut Snapshot)) -> bool {
        let before = self.now.clone();
        edit(&mut self.now);
        if self.now == before {
            return false;
        }
        self.undo.push(before);
        let excess = self.undo.len().saturating_sub(HISTORY_CAP);
        self.undo.drain(..excess);
        self.redo.clear();
        self.nudge_burst = None;
        true
    }

    pub fn push(&mut self, mark: Mark) {
        self.commit(|s| s.marks.push(mark));
    }

    pub fn set_crop(&mut self, crop: Option<Area>) {
        self.commit(|s| s.crop = crop);
    }

    pub fn replace(&mut self, index: usize, mark: Mark) -> bool {
        self.commit(|s| {
            if let Some(m) = s.marks.get_mut(index) {
                *m = mark;
            }
        })
    }

    pub fn remove(&mut self, index: usize) -> bool {
        self.commit(|s| {
            if index < s.marks.len() {
                s.marks.remove(index);
            }
        })
    }

    pub fn restyle(&mut self, index: usize, style: Restyle) -> bool {
        self.commit(|s| {
            if let Some(m) = s.marks.get_mut(index) {
                m.restyle(style);
            }
        })
    }

    pub fn nudge(&mut self, index: usize, dx: f64, dy: f64) -> bool {
        self.nudge_at(index, dx, dy, Instant::now())
    }

    /// Moves one mark by an arrow-key step; a run of steps on the same mark, each within
    /// `NUDGE_BURST` of the last, folds into the run's first undo step.
    fn nudge_at(&mut self, index: usize, dx: f64, dy: f64, at: Instant) -> bool {
        let joins = self.nudge_burst.is_some_and(|(i, last)| {
            i == index && at.saturating_duration_since(last) <= NUDGE_BURST
        }) && self.can_undo();
        let moved = if joins {
            self.now.marks.get_mut(index).is_some_and(|m| {
                let was = m.shape.clone();
                m.shape.translate(dx, dy);
                m.shape != was
            })
        } else {
            self.commit(|s| {
                if let Some(m) = s.marks.get_mut(index) {
                    m.shape.translate(dx, dy);
                }
            })
        };
        if moved {
            self.redo.clear();
            self.nudge_burst = Some((index, at));
        }
        moved
    }

    pub fn retext(&mut self, index: usize, text: &str) -> bool {
        let text = text.trim();
        self.commit(|s| {
            if text.is_empty() {
                if matches!(
                    s.marks.get(index).map(|m| &m.shape),
                    Some(Shape::Text { .. })
                ) {
                    s.marks.remove(index);
                }
            } else if let Some(Shape::Text { text: t, .. }) =
                s.marks.get_mut(index).map(|m| &mut m.shape)
            {
                text.clone_into(t);
            }
        })
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            return false;
        };
        self.nudge_burst = None;
        self.redo.push(std::mem::replace(&mut self.now, prev));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.nudge_burst = None;
        self.undo.push(std::mem::replace(&mut self.now, next));
        let excess = self.undo.len().saturating_sub(HISTORY_CAP);
        self.undo.drain(..excess);
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

/// A decoded screenshot: premultiplied native-endian ARGB32 rows, as Cairo stores them.
#[derive(Clone, Debug)]
pub struct Image {
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub data: Vec<u8>,
}

impl Image {
    pub fn from_surface(src: &cairo::ImageSurface) -> Result<Self> {
        let (width, height) = (src.width(), src.height());
        let mut out = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)?;
        {
            let cr = cairo::Context::new(&out)?;
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_surface(src, 0.0, 0.0)?;
            cr.paint()?;
        }
        out.flush();
        let stride = usize::try_from(out.stride())?;
        let data = out.data()?.to_vec();
        Ok(Self {
            width,
            height,
            stride,
            data,
        })
    }

    pub fn from_pixbuf(pb: &Pixbuf) -> Result<Self> {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, pb.width(), pb.height())?;
        {
            let cr = cairo::Context::new(&surface)?;
            cr.set_source_pixbuf(pb, 0.0, 0.0);
            cr.paint()?;
        }
        Self::from_surface(&surface)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let png = File::open(path)
            .map_err(anyhow::Error::from)
            .and_then(|mut f| Ok(cairo::ImageSurface::create_from_png(&mut f)?));
        match png {
            Ok(surface) => Self::from_surface(&surface),
            Err(_) => {
                let pb = Pixbuf::from_file(path).context("decode screenshot")?;
                Self::from_pixbuf(&pb)
            }
        }
    }

    fn surface_from(&self, data: Vec<u8>) -> Result<cairo::ImageSurface> {
        Ok(cairo::ImageSurface::create_for_data(
            data,
            cairo::Format::ARgb32,
            self.width,
            self.height,
            i32::try_from(self.stride)?,
        )?)
    }

    /// The pixels with every redaction burned in, painted the studio's way from `cells`
    /// (made here when none are given and a redaction needs them).
    fn redacted(
        &self,
        redactions: &[(Area, Redact)],
        cells: Option<&RedactionCells>,
    ) -> Result<cairo::ImageSurface> {
        let surface = self.surface_from(self.data.clone())?;
        if redactions.is_empty() {
            return Ok(surface);
        }
        let made;
        let cells = match cells {
            Some(c) => Some(c),
            None if redactions.iter().any(|(_, s)| *s != Redact::Solid) => {
                made = RedactionCells::new(self)?;
                Some(&made)
            }
            None => None,
        };
        {
            let cr = cairo::Context::new(&surface)?;
            let unit = unit_for(self.width, self.height);
            for (area, style) in redactions {
                draw_redaction(&cr, *area, *style, cells, unit)?;
            }
        }
        surface.flush();
        Ok(surface)
    }
}

/// How big marks are drawn on a `width`×`height` picture: the studio's unit, so a mark is
/// the same size in either editor. HiDPI screenshots get thicker ink; small ones stay legible.
pub fn unit_for(width: i32, height: i32) -> f64 {
    (f64::from(width.max(height)) / SPEC.unit_basis).max(SPEC.unit_min)
}

/// The grids a redaction is painted from, the studio's way: the whole picture averaged into
/// one cell per mosaic block, and a coarse grid smoothed up to a fine one for the blur.
/// Cells cover the whole image, so moving a redaction never reshuffles its blocks.
pub struct RedactionCells {
    pixelate: cairo::ImageSurface,
    blur: cairo::ImageSurface,
    size: (f64, f64),
}

/// Columns and rows of the pixelate, coarse-blur and fine-blur grids for a `w`×`h` picture.
pub fn redaction_cell_sizes(w: i32, h: i32) -> [(i32, i32); 3] {
    let u = unit_for(w, h);
    let r = &SPEC.redact;
    let cells = |side: f64| {
        (
            (f64::from(w) / side).round().max(1.0) as i32,
            (f64::from(h) / side).round().max(1.0) as i32,
        )
    };
    [
        cells(r.pixelate_cell_min.max(r.pixelate_cell * u)),
        cells(r.blur_coarse_min.max(r.blur_coarse * u)),
        cells(r.blur_fine_min.max(r.blur_fine * u)),
    ]
}

impl RedactionCells {
    pub fn new(img: &Image) -> Result<Self> {
        let [pixelate, coarse, fine] = redaction_cell_sizes(img.width, img.height);
        let coarse = average_down(img, coarse)?;
        let blur = cairo::ImageSurface::create(cairo::Format::ARgb32, fine.0, fine.1)?;
        {
            let cr = cairo::Context::new(&blur)?;
            cr.scale(
                f64::from(fine.0) / f64::from(coarse.width()),
                f64::from(fine.1) / f64::from(coarse.height()),
            );
            cr.set_source_surface(&coarse, 0.0, 0.0)?;
            cr.source().set_filter(cairo::Filter::Bilinear);
            cr.source().set_extend(cairo::Extend::Pad);
            cr.set_operator(cairo::Operator::Source);
            cr.paint()?;
        }
        blur.flush();
        Ok(Self {
            pixelate: average_down(img, pixelate)?,
            blur,
            size: (f64::from(img.width), f64::from(img.height)),
        })
    }
}

/// `img` shrunk to `cols`×`rows`, each cell the mean of the pixels it covers.
fn average_down(img: &Image, (cols, rows): (i32, i32)) -> Result<cairo::ImageSurface> {
    let (w, h) = (img.width.max(1) as usize, img.height.max(1) as usize);
    let (cols, rows) = (cols.max(1) as usize, rows.max(1) as usize);
    let mut sums = vec![[0u64; 5]; cols * rows];
    for y in 0..h {
        let cy = y * rows / h;
        let row = &img.data[y * img.stride..y * img.stride + w * 4];
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            let cell = &mut sums[cy * cols + x * cols / w];
            for (s, c) in cell.iter_mut().zip(p) {
                *s += u64::from(*c);
            }
            cell[4] += 1;
        }
    }
    let mut out = cairo::ImageSurface::create(cairo::Format::ARgb32, cols as i32, rows as i32)?;
    let stride = usize::try_from(out.stride())?;
    {
        let mut data = out.data()?;
        for (i, cell) in sums.iter().enumerate() {
            let n = cell[4].max(1);
            let at = (i / cols) * stride + (i % cols) * 4;
            for c in 0..4 {
                data[at + c] = ((cell[c] + n / 2) / n).min(255) as u8;
            }
        }
    }
    out.mark_dirty();
    Ok(out)
}

/// One redaction, clipped to its rounded box: mosaic blocks, a frosted blur or a solid bar.
/// Without cells (still being made) a pixelate or blur shows the studio's pending fill.
pub fn draw_redaction(
    cr: &cairo::Context,
    area: Area,
    style: Redact,
    cells: Option<&RedactionCells>,
    unit: f64,
) -> Result<(), cairo::Error> {
    if area.w <= 0.0 || area.h <= 0.0 {
        return Ok(());
    }
    let r = &SPEC.redact;
    cr.save()?;
    let (shape, radius) = redaction_shape(area, r.radius * unit);
    round_rect(cr, shape, radius);
    cr.clip();
    let grid = cells.and_then(|c| match style {
        Redact::Pixelate => Some((&c.pixelate, cairo::Filter::Nearest, c.size)),
        Redact::Blur => Some((&c.blur, cairo::Filter::Bilinear, c.size)),
        Redact::Solid => None,
    });
    match grid {
        Some((surface, filter, (w, h))) => {
            cr.scale(
                w / f64::from(surface.width()),
                h / f64::from(surface.height()),
            );
            cr.set_source_surface(surface, 0.0, 0.0)?;
            cr.source().set_filter(filter);
            cr.source().set_extend(cairo::Extend::Pad);
            cr.paint()?;
        }
        None => {
            if style == Redact::Solid {
                r.solid
            } else {
                r.pending
            }
            .set(cr);
            cr.paint()?;
        }
    }
    cr.restore()
}

/// The rounded box a redaction paints: grown just enough that its corners still cover every
/// pixel of the box that was drawn, so rounding never leaves an original pixel showing.
pub fn redaction_shape(area: Area, radius: f64) -> (Area, f64) {
    let r = radius.min(area.w * 0.5).min(area.h * 0.5).max(0.0);
    let grow = if r > 0.0 {
        r * (std::f64::consts::SQRT_2 - 1.0) + 0.5
    } else {
        0.0
    };
    (area.inflate(grow), r + grow)
}

/// A rounded rectangle with circular corners, the shape a canvas `roundRect` draws.
fn round_rect(cr: &cairo::Context, a: Area, r: f64) {
    use std::f64::consts::FRAC_PI_2;
    let r = r.max(0.0).min(a.w * 0.5).min(a.h * 0.5);
    cr.new_sub_path();
    cr.arc(a.x + a.w - r, a.y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(a.x + a.w - r, a.y + a.h - r, r, 0.0, FRAC_PI_2);
    cr.arc(a.x + r, a.y + a.h - r, r, FRAC_PI_2, 2.0 * FRAC_PI_2);
    cr.arc(a.x + r, a.y + r, r, 2.0 * FRAC_PI_2, 3.0 * FRAC_PI_2);
    cr.close_path();
}

/// The tapered arrow the studio draws: a 7-point outline from tail to tip, `w` the stroke.
pub fn arrow_outline(from: (f64, f64), to: (f64, f64), w: f64) -> Option<[(f64, f64); 7]> {
    let k = &SPEC.arrow;
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = dx.hypot(dy);
    if len < 1.0 {
        return None;
    }
    let (ux, uy) = (dx / len, dy / len);
    let (nx, ny) = (-uy, ux);
    let head = (w * k.head).min(len * k.head_max_of_length);
    let wing = (w * k.wing)
        .min(len * k.wing_max_of_length)
        .max(w * k.wing_min);
    let base = (to.0 - ux * head, to.1 - uy * head);
    let sweep = head * k.sweep;
    let (tail, neck) = (w * k.tail, w * k.neck);
    let at = |p: (f64, f64), along: f64, side: f64| {
        (p.0 + ux * along + nx * side, p.1 + uy * along + ny * side)
    };
    Some([
        at(from, 0.0, tail),
        at(base, sweep, neck),
        at(base, -sweep, wing),
        to,
        at(base, -sweep, -wing),
        at(base, sweep, -neck),
        at(from, 0.0, -tail),
    ])
}

fn arrow_path(cr: &cairo::Context, from: (f64, f64), to: (f64, f64), w: f64) -> bool {
    let Some(points) = arrow_outline(from, to, w) else {
        return false;
    };
    cr.new_path();
    cr.move_to(points[0].0, points[0].1);
    for p in &points[1..] {
        cr.line_to(p.0, p.1);
    }
    cr.close_path();
    true
}

fn ellipse_path(cr: &cairo::Context, a: Area) {
    cr.new_path();
    if a.w < 0.5 || a.h < 0.5 {
        return;
    }
    let m = cr.matrix();
    cr.translate(a.x + a.w * 0.5, a.y + a.h * 0.5);
    cr.scale(a.w * 0.5, a.h * 0.5);
    cr.arc(0.0, 0.0, 1.0, 0.0, TAU);
    cr.set_matrix(m);
}

fn pen_path(cr: &cairo::Context, points: &[(f64, f64)]) {
    cr.new_path();
    let Some(&first) = points.first() else {
        return;
    };
    cr.move_to(first.0, first.1);
    if points.len() < 3 {
        let last = points.last().copied().unwrap_or(first);
        cr.line_to(last.0, last.1);
        return;
    }
    let mut from = first;
    for w in points[1..].windows(2) {
        let (c, next) = (w[0], w[1]);
        let end = ((c.0 + next.0) * 0.5, (c.1 + next.1) * 0.5);
        cr.curve_to(
            from.0 + (c.0 - from.0) * 2.0 / 3.0,
            from.1 + (c.1 - from.1) * 2.0 / 3.0,
            end.0 + (c.0 - end.0) * 2.0 / 3.0,
            end.1 + (c.1 - end.1) * 2.0 / 3.0,
            end.0,
            end.1,
        );
        from = end;
    }
    if let Some(last) = points.last() {
        cr.line_to(last.0, last.1);
    }
}

fn shadowed(
    cr: &cairo::Context,
    unit: f64,
    path: impl Fn(&cairo::Context),
    paint: impl Fn(&cairo::Context) -> Result<(), cairo::Error>,
) -> Result<(), cairo::Error> {
    cr.save()?;
    cr.translate(0.0, SPEC.shadow.dy * unit);
    path(cr);
    cr.set_source_rgba(0.0, 0.0, 0.0, SPEC.shadow.alpha);
    paint(cr)?;
    cr.restore()?;
    Ok(())
}

fn stroked(
    cr: &cairo::Context,
    mark: &Mark,
    unit: f64,
    path: impl Fn(&cairo::Context),
) -> Result<(), cairo::Error> {
    cr.set_line_width(mark.width(unit));
    shadowed(cr, unit, &path, |cr| cr.stroke())?;
    path(cr);
    mark.color.set(cr);
    cr.stroke()
}

fn text_layout(
    cr: &cairo::Context,
    text: &str,
    desc: &pango::FontDescription,
    tracking: f64,
) -> Result<pango::Layout, cairo::Error> {
    let ctx = pangocairo::functions::create_context(cr);
    let mut options = cairo::FontOptions::new()?;
    options.set_hint_metrics(cairo::HintMetrics::Off);
    options.set_hint_style(cairo::HintStyle::None);
    options.set_antialias(cairo::Antialias::Gray);
    pangocairo::functions::context_set_font_options(&ctx, Some(&options));
    let layout = pango::Layout::new(&ctx);
    layout.set_font_description(Some(desc));
    let attrs = pango::AttrList::new();
    let px = desc.size() as f64 / f64::from(pango::SCALE);
    let track = (tracking * px * f64::from(pango::SCALE)).round() as i32;
    if track != 0 {
        attrs.insert(pango::AttrInt::new_letter_spacing(track));
    }
    layout.set_attributes(Some(&attrs));
    layout.set_text(text);
    Ok(layout)
}

fn label_layout(
    cr: &cairo::Context,
    text: &str,
    font: TextFont,
    px: f64,
) -> Result<pango::Layout, cairo::Error> {
    text_layout(cr, text, &font.description(px), font.tracking())
}

fn pixels_of(r: pango::Rectangle) -> (f64, f64, f64, f64) {
    let s = f64::from(pango::SCALE);
    (
        f64::from(r.x()) / s,
        f64::from(r.y()) / s,
        f64::from(r.width()) / s,
        f64::from(r.height()) / s,
    )
}

/// One line's logical width at `px` in `font`, as the label is set.
pub fn measure_text(text: &str, font: TextFont, px: f64) -> (f64, f64) {
    let measured = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1)
        .ok()
        .and_then(|s| cairo::Context::new(&s).ok())
        .and_then(|cr| label_layout(&cr, text, font, px).ok())
        .map(|l| {
            let (_, _, w, h) = pixels_of(l.extents().1);
            (w, h)
        });
    measured.unwrap_or_else(|| {
        let longest = text.lines().map(|l| l.chars().count()).max().unwrap_or(0);
        (
            longest as f64 * px * 0.6,
            text.lines().count().max(1) as f64 * px * 1.25,
        )
    })
}

/// A text mark's type size in pixels.
pub fn text_px(size: Size, unit: f64) -> f64 {
    (SPEC.text.font_size * size.scale() * unit).round()
}

/// A text mark's box, the studio's: anchored at its left edge, centred on `at`, one line
/// height per line. Pill or outlined, the box is the same.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub pad_x: f64,
    pub pad_y: f64,
    pub line_h: f64,
    pub r: f64,
}

pub fn text_box(at: (f64, f64), line_widths: &[f64], size: Size, unit: f64) -> TextBox {
    let t = &SPEC.text;
    let k = size.scale() * unit;
    let lines = line_widths.len().max(1) as f64;
    let width = line_widths.iter().copied().fold(0.0, f64::max);
    let pad_x = t.pad_x * k;
    let h = (t.height + (lines - 1.0) * t.line_height) * k;
    TextBox {
        x: at.0,
        y: at.1 - h * 0.5,
        w: width + pad_x * 2.0,
        h,
        pad_x,
        pad_y: (t.height - t.line_height) * 0.5 * k,
        line_h: t.line_height * k,
        r: t.radius * k,
    }
}

fn text_box_of(at: (f64, f64), text: &str, font: TextFont, size: Size, unit: f64) -> TextBox {
    let px = text_px(size, unit);
    let widths: Vec<f64> = text
        .split('\n')
        .map(|l| measure_text(l, font, px).0)
        .collect();
    text_box(at, &widths, size, unit)
}

pub fn text_bounds(
    at: (f64, f64),
    text: &str,
    font: TextFont,
    _pill: bool,
    size: Size,
    unit: f64,
) -> Area {
    let b = text_box_of(at, text, font, size, unit);
    Area {
        x: b.x,
        y: b.y,
        w: b.w,
        h: b.h,
    }
}

fn sheen(y0: f64, y1: f64, top: f64, stop: f64) -> cairo::LinearGradient {
    let g = cairo::LinearGradient::new(0.0, y0, 0.0, y1);
    g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, top);
    g.add_color_stop_rgba(stop, 1.0, 1.0, 1.0, 0.0);
    g
}

fn draw_text(
    cr: &cairo::Context,
    at: (f64, f64),
    text: &str,
    (font, pill): (TextFont, bool),
    mark: &Mark,
    unit: f64,
) -> Result<(), cairo::Error> {
    if text.is_empty() {
        return Ok(());
    }
    let t = &SPEC.text;
    let k = mark.size.scale() * unit;
    let px = text_px(mark.size, unit);
    let b = text_box_of(at, text, font, mark.size, unit);
    if pill {
        for s in &t.shadows {
            let d = s.spread * k;
            round_rect(
                cr,
                Area {
                    x: b.x - d,
                    y: b.y - d + s.dy * k,
                    w: b.w + 2.0 * d,
                    h: b.h + 2.0 * d,
                },
                b.r + d,
            );
            cr.set_source_rgba(0.0, 0.0, 0.0, s.alpha);
            cr.fill()?;
        }
        round_rect(
            cr,
            Area {
                x: b.x,
                y: b.y,
                w: b.w,
                h: b.h,
            },
            b.r,
        );
        mark.color.set(cr);
        cr.fill_preserve()?;
        cr.set_source(sheen(b.y, b.y + b.h, t.sheen_top, t.sheen_stop))?;
        cr.fill()?;
    }
    for (i, line) in text.split('\n').enumerate() {
        let layout = label_layout(cr, line, font, px)?;
        let (lx, ly, _, lh) = pixels_of(layout.extents().1);
        let mid = b.y + b.pad_y + b.line_h * (i as f64 + 0.5) + t.baseline_nudge * k;
        cr.new_path();
        cr.move_to(b.x + b.pad_x - lx, mid - lh * 0.5 - ly);
        if pill {
            ink_on(mark.color).set(cr);
            pangocairo::functions::show_layout(cr, &layout);
            continue;
        }
        pangocairo::functions::layout_path(cr, &layout);
        t.outline.color.set(cr);
        cr.set_line_width(t.outline.width_of_font * px);
        cr.set_line_join(cairo::LineJoin::Round);
        cr.stroke_preserve()?;
        mark.color.set(cr);
        cr.fill()?;
    }
    Ok(())
}

/// Draws one vector mark in image pixels. Redactions are burned into the pixels instead.
pub fn draw_mark(cr: &cairo::Context, mark: &Mark, unit: f64) -> Result<(), cairo::Error> {
    let w = mark.width(unit);
    cr.save()?;
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_line_cap(cairo::LineCap::Round);
    match &mark.shape {
        Shape::Arrow { from, to } => {
            let (from, to) = (*from, *to);
            let path = |cr: &cairo::Context| {
                arrow_path(cr, from, to, w);
            };
            shadowed(cr, unit, path, |cr| {
                cr.set_line_width(SPEC.arrow.shadow_spread * unit);
                cr.fill_preserve()?;
                cr.stroke()
            })?;
            if arrow_path(cr, from, to, w) {
                mark.color.set(cr);
                cr.fill()?;
            }
        }
        Shape::Rect(a) => {
            let a = *a;
            let r = SPEC.rect.radius * unit;
            stroked(cr, mark, unit, |cr| {
                cr.new_path();
                round_rect(cr, a, r);
            })?;
        }
        Shape::Ellipse(a) => {
            let a = *a;
            stroked(cr, mark, unit, |cr| ellipse_path(cr, a))?;
        }
        Shape::Pen(points) => stroked(cr, mark, unit, |cr| pen_path(cr, points))?,
        Shape::Line { from, to } => {
            let points = [*from, *to];
            stroked(cr, mark, unit, |cr| pen_path(cr, &points))?;
        }
        Shape::Marker(points) => {
            cr.push_group();
            pen_path(cr, points);
            cr.set_line_width(w);
            let c = mark.color;
            cr.set_source_rgb(c.r, c.g, c.b);
            cr.stroke()?;
            cr.pop_group_to_source()?;
            cr.paint_with_alpha(SPEC.highlight.alpha)?;
        }
        Shape::Image { area, pixels } => draw_inserted(cr, *area, pixels)?,
        Shape::Highlight(a) => {
            round_rect(cr, *a, SPEC.highlight.radius * unit);
            let c = mark.color;
            cr.set_source_rgba(c.r, c.g, c.b, SPEC.highlight.alpha);
            cr.fill()?;
        }
        Shape::Spotlight(a) => {
            let s = &SPEC.spotlight;
            let r = s.radius * unit;
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
            cr.new_path();
            let far = 1.0e5;
            cr.rectangle(-far, -far, 2.0 * far, 2.0 * far);
            round_rect(cr, *a, r);
            s.dim.set(cr);
            cr.fill()?;
            round_rect(cr, *a, r);
            s.line.set(cr);
            cr.set_line_width(s.line_width * unit);
            cr.stroke()?;
        }
        Shape::Redact { .. } => {}
        Shape::Step { at, n } => draw_step(cr, *at, *n, mark, unit)?,
        Shape::Text {
            at,
            text,
            font,
            pill,
        } => draw_text(cr, *at, text, (*font, *pill), mark, unit)?,
    }
    cr.restore()
}

thread_local! {
    /// Cairo surfaces of placed pictures, made once per picture on the thread that draws it.
    static INSERTED: RefCell<Vec<(std::sync::Weak<Image>, cairo::ImageSurface)>> =
        const { RefCell::new(Vec::new()) };
}

fn inserted_surface(pixels: &Inserted) -> Result<cairo::ImageSurface, cairo::Error> {
    INSERTED.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|(weak, _)| weak.strong_count() > 0);
        if let Some((_, surface)) = cache
            .iter()
            .find(|(weak, _)| std::ptr::eq(weak.as_ptr(), Arc::as_ptr(&pixels.0)))
        {
            return Ok(surface.clone());
        }
        let img = &pixels.0;
        let surface = cairo::ImageSurface::create_for_data(
            img.data.clone(),
            cairo::Format::ARgb32,
            img.width,
            img.height,
            i32::try_from(img.stride).map_err(|_| cairo::Error::InvalidStride)?,
        )?;
        cache.push((Arc::downgrade(&pixels.0), surface.clone()));
        Ok(surface)
    })
}

/// Drops this thread's cached surfaces of placed pictures no mark holds any more.
fn prune_inserted_surfaces() {
    INSERTED.with(|cache| {
        cache
            .borrow_mut()
            .retain(|(weak, _)| weak.strong_count() > 0);
    });
}

/// Drops every cached placed-picture surface on this thread: an export draws each once, so
/// a worker thread keeps nothing after it.
fn release_inserted_surfaces() {
    INSERTED.with(|cache| cache.borrow_mut().clear());
}

#[cfg(test)]
fn inserted_surfaces_cached() -> usize {
    INSERTED.with(|cache| cache.borrow().len())
}

/// A placed picture stretched over `area`, smoothly filtered.
fn draw_inserted(cr: &cairo::Context, area: Area, pixels: &Inserted) -> Result<(), cairo::Error> {
    if area.w < 0.5 || area.h < 0.5 {
        return Ok(());
    }
    let surface = inserted_surface(pixels)?;
    cr.save()?;
    cr.rectangle(area.x, area.y, area.w, area.h);
    cr.clip();
    cr.translate(area.x, area.y);
    cr.scale(
        area.w / f64::from(surface.width().max(1)),
        area.h / f64::from(surface.height().max(1)),
    );
    cr.set_source_surface(&surface, 0.0, 0.0)?;
    cr.source().set_filter(cairo::Filter::Good);
    cr.paint()?;
    cr.restore()
}

/// Badge radius for a step stamp of `size`.
pub fn step_radius(size: Size, unit: f64) -> f64 {
    SPEC.step.radius * size.scale() * unit
}

/// The numeral's size in pixels: three digits and up set smaller to stay inside the badge.
pub fn step_px(size: Size, n: u32, unit: f64) -> f64 {
    let long = if n > 99 {
        SPEC.step.long_number_scale
    } else {
        1.0
    };
    (SPEC.step.font_size * size.scale() * long * unit).round()
}

/// Near-black ink on bright fills (amber, white), white on the rest: the studio's rule.
fn ink_on(c: Rgba) -> Rgba {
    let luma = 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b;
    if luma > SPEC.ink.luma_threshold {
        SPEC.ink.dark
    } else {
        SPEC.ink.light
    }
}

/// A circular badge in the swatch colour with a bold centred numeral, a soft layered drop
/// shadow, a top sheen and a white ring.
fn draw_step(
    cr: &cairo::Context,
    (x, y): (f64, f64),
    n: u32,
    mark: &Mark,
    unit: f64,
) -> Result<(), cairo::Error> {
    let k = &SPEC.step;
    let z = mark.size.scale() * unit;
    let r = step_radius(mark.size, unit);
    for s in &k.shadows {
        cr.new_sub_path();
        cr.arc(x, y + k.shadow_dy * z, r + s.spread * z, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, s.alpha);
        cr.fill()?;
    }
    cr.new_sub_path();
    cr.arc(x, y, r, 0.0, TAU);
    mark.color.set(cr);
    cr.fill_preserve()?;
    cr.set_source(sheen(y - r, y + r, k.sheen_top, k.sheen_stop))?;
    cr.fill_preserve()?;
    k.ring_color.set(cr);
    cr.set_line_width(k.ring * z);
    cr.stroke()?;
    let mut desc = pango::FontDescription::new();
    desc.set_family(&pango_family(&SPEC.font_family));
    desc.set_weight(pango_weight(k.font_weight));
    desc.set_absolute_size(step_px(mark.size, n, unit) * f64::from(pango::SCALE));
    let layout = text_layout(cr, &n.to_string(), &desc, 0.0)?;
    let (lx, ly, lw, lh) = pixels_of(layout.extents().1);
    cr.move_to(x - lx - lw * 0.5, y + k.baseline_nudge * z - ly - lh * 0.5);
    ink_on(mark.color).set(cr);
    pangocairo::functions::show_layout(cr, &layout);
    Ok(())
}

/// Burns redactions into a copy of the pixels, draws every vector mark on top at 1:1, then
/// crops. Nothing is downsampled.
pub fn flatten(img: &Image, snap: &Snapshot) -> Result<cairo::ImageSurface> {
    render_pixels(img, snap, true)
}

fn crop_pixels(img: &Image, snap: &Snapshot) -> [i32; 4] {
    snap.crop
        .and_then(|crop| crop.pixels(img.width, img.height))
        .unwrap_or([0, 0, img.width, img.height])
}

/// The unit marks are drawn at: the studio's, for the picture as it is saved (cropped).
fn mark_unit(img: &Image, snap: &Snapshot) -> f64 {
    let [_, _, w, h] = crop_pixels(img, snap);
    unit_for(w, h)
}

/// The pixels with redactions burned in, then every mark (`with_marks`) or only the marks
/// the studio can't draw (markers, placed pictures), which belong to the saved base.
fn render_pixels(img: &Image, snap: &Snapshot, with_marks: bool) -> Result<cairo::ImageSurface> {
    let full = img.redacted(&snap.redactions(), None)?;
    {
        let cr = cairo::Context::new(&full)?;
        let unit = mark_unit(img, snap);
        let drawn = snap
            .marks
            .iter()
            .filter(|m| with_marks || m.is_burned())
            .try_for_each(|mark| draw_mark(&cr, mark, unit));
        release_inserted_surfaces();
        drawn?;
    }
    full.flush();
    let [x, y, w, h] = crop_pixels(img, snap);
    if [x, y, w, h] == [0, 0, img.width, img.height] {
        return Ok(full);
    }
    let out = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
    {
        let cr = cairo::Context::new(&out)?;
        cr.set_operator(cairo::Operator::Source);
        cr.set_source_surface(&full, -f64::from(x), -f64::from(y))?;
        cr.paint()?;
    }
    out.flush();
    Ok(out)
}

fn editable_annotations(snap: &Snapshot, [ox, oy, w, h]: [i32; 4]) -> Vec<AnnotationItem> {
    let norm = |(x, y): (f64, f64)| AnnotationPoint {
        x: (x - f64::from(ox)) / f64::from(w),
        y: (y - f64::from(oy)) / f64::from(h),
    };
    let channel = |v: f64| (v * 255.0).round() as u8;
    snap.marks
        .iter()
        .enumerate()
        .filter_map(|(index, mark)| {
            let mut item = AnnotationItem {
                id: format!("qa-{index}"),
                kind: String::new(),
                x1: 0.0,
                y1: 0.0,
                x2: 0.0,
                y2: 0.0,
                color: format!(
                    "#{:02X}{:02X}{:02X}",
                    channel(mark.color.r),
                    channel(mark.color.g),
                    channel(mark.color.b)
                ),
                stroke_width: mark.size.stroke_width(),
                text: None,
                step_number: None,
                points: None,
                redact_style: None,
                font: None,
                pill: None,
            };
            let area = |a: Area| (a.corner(0), a.corner(3));
            let (kind, (a, b)) = match &mark.shape {
                Shape::Redact { .. } | Shape::Marker(_) | Shape::Image { .. } => return None,
                Shape::Arrow { from, to } => ("arrow", (*from, *to)),
                Shape::Line { from, to } => {
                    item.points = Some(vec![norm(*from), norm(*to)]);
                    ("pen", area(Area::between(*from, *to)))
                }
                Shape::Rect(a) => ("rect", area(*a)),
                Shape::Ellipse(a) => ("ellipse", area(*a)),
                Shape::Highlight(a) => ("highlight", area(*a)),
                Shape::Spotlight(a) => ("spotlight", area(*a)),
                Shape::Pen(points) => {
                    item.points = Some(points.iter().copied().map(norm).collect());
                    ("pen", area(Area::bbox(points)?))
                }
                Shape::Step { at, n } => {
                    item.step_number = Some(*n);
                    ("step", (*at, *at))
                }
                Shape::Text {
                    at,
                    text,
                    font,
                    pill,
                } => {
                    item.text = Some(text.clone());
                    item.font = Some(
                        match font {
                            TextFont::Sans => "sans",
                            TextFont::Display => "display",
                            TextFont::Mono => "mono",
                        }
                        .into(),
                    );
                    item.pill = Some(*pill);
                    ("text", (*at, *at))
                }
            };
            let (a, b) = (norm(a), norm(b));
            item.kind = kind.into();
            (item.x1, item.y1, item.x2, item.y2) = (a.x, a.y, b.x, b.y);
            Some(item)
        })
        .collect()
}

fn load_mark(item: &AnnotationItem, (w, h): (i32, i32)) -> Option<Mark> {
    let px = |x, y| (x * f64::from(w), y * f64::from(h));
    let a = px(item.x1, item.y1);
    let b = px(item.x2, item.y2);
    let bounds = Area::between(a, b);
    let shape = match item.kind.as_str() {
        "arrow" => Shape::Arrow { from: a, to: b },
        "rect" => Shape::Rect(bounds),
        "ellipse" => Shape::Ellipse(bounds),
        "highlight" => Shape::Highlight(bounds),
        "spotlight" => Shape::Spotlight(bounds),
        "pen" => match item.points.as_deref()? {
            [from, to] => Shape::Line {
                from: px(from.x, from.y),
                to: px(to.x, to.y),
            },
            points => Shape::Pen(points.iter().map(|point| px(point.x, point.y)).collect()),
        },
        "step" => Shape::Step {
            at: a,
            n: item.step_number.unwrap_or(1),
        },
        "text" => Shape::Text {
            at: a,
            text: item.text.clone().unwrap_or_default(),
            font: match item.font.as_deref() {
                Some("mono") => TextFont::Mono,
                Some("display") => TextFont::Display,
                _ => TextFont::Sans,
            },
            pill: item.pill.unwrap_or(true),
        },
        "blur" => Shape::Redact {
            area: bounds,
            style: match item.redact_style.as_deref() {
                Some("solid") => Redact::Solid,
                Some("blur") => Redact::Blur,
                _ => Redact::Pixelate,
            },
        },
        _ => return None,
    };
    Some(Mark {
        shape,
        color: gdk::RGBA::parse(&item.color).map_or(SWATCHES[0].1, Rgba::from),
        size: Size::from_stroke_width(item.stroke_width),
    })
}

/// Wraps a flattened screenshot surface in a CleanShot-style studio gradient backdrop,
/// soft drop shadow, and rounded corners (when `pad_px > 0`).
pub fn frame_pad_for(width: i32, height: i32) -> i32 {
    ((f64::from(width.min(height)) * 0.06).round() as i32).clamp(32, 96)
}

pub fn frame_surface(inner: &cairo::ImageSurface, pad_px: i32) -> Result<cairo::ImageSurface> {
    let pad = pad_px.max(0);
    if pad == 0 {
        return Ok(inner.clone());
    }
    let iw = inner.width();
    let ih = inner.height();
    let ow = iw + pad * 2;
    let oh = ih + pad * 2;
    let out = cairo::ImageSurface::create(cairo::Format::ARgb32, ow, oh)?;
    {
        let cr = cairo::Context::new(&out)?;
        let grad = cairo::LinearGradient::new(0.0, 0.0, f64::from(ow), f64::from(oh));
        grad.add_color_stop_rgb(0.0, 0.165, 0.175, 0.215);
        grad.add_color_stop_rgb(0.52, 0.095, 0.100, 0.125);
        grad.add_color_stop_rgb(1.0, 0.055, 0.058, 0.072);
        cr.set_source(&grad)?;
        cr.paint()?;

        let radius = (f64::from(pad) * 0.36).clamp(10.0, 22.0);
        let px = f64::from(pad);
        let py = f64::from(pad);
        let fw = f64::from(iw);
        let fh = f64::from(ih);
        for (spread, dy, alpha) in [(18.0, 12.0, 0.10), (10.0, 8.0, 0.16), (4.0, 4.0, 0.22)] {
            glass::rounded_rect(
                &cr,
                px - spread * 0.5,
                py + dy - spread * 0.5,
                fw + spread,
                fh + spread,
                radius + spread * 0.35,
            );
            cr.set_source_rgba(0.0, 0.0, 0.0, alpha);
            cr.fill()?;
        }

        cr.save()?;
        glass::rounded_rect(&cr, px, py, fw, fh, radius);
        cr.clip();
        cr.set_source_surface(inner, px, py)?;
        cr.paint()?;
        cr.restore()?;

        glass::rounded_rect(&cr, px + 0.5, py + 0.5, fw - 1.0, fh - 1.0, radius);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
        cr.set_line_width(1.0);
        cr.stroke()?;
    }
    out.flush();
    Ok(out)
}

pub fn encode_png(surface: &cairo::ImageSurface) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    surface.write_to_png(&mut png)?;
    Ok(png)
}

/// The size of the preview well inside a `monitor` (logical px) for an `image` (px): up to
/// 82% of the output and 1240×820 for the whole frame, at least 560×380, aspect kept.
pub fn canvas_size(image: (i32, i32), monitor: (i32, i32)) -> (i32, i32) {
    let frame_w = (f64::from(monitor.0) * SCREEN_SHARE).clamp(MIN_W, MAX_W);
    let frame_h = (f64::from(monitor.1) * SCREEN_SHARE).clamp(MIN_H, MAX_H);
    let avail_w = frame_w - 2.0 * PAD;
    let avail_h = frame_h - 2.0 * PAD - TOOLBAR_H;
    let (iw, ih) = (f64::from(image.0.max(1)), f64::from(image.1.max(1)));
    let s = (avail_w / iw).min(avail_h / ih).min(1.0);
    let w = (iw * s).round().max(MIN_W - 2.0 * PAD);
    let h = (ih * s).round().max(MIN_H - 2.0 * PAD - TOOLBAR_H);
    (w as i32, h as i32)
}

fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_file_as(path, bytes, None)
}

/// Replaces `path` with `bytes` through a private temp file. With `share` (a umask), the whole
/// file is made readable as any the person saves under it before it takes the name.
fn replace_file_as(path: &Path, bytes: &[u8], share: Option<u32>) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("no folder"))?;
    let tmp = write_new(
        dir,
        |n| format!(".annotate-{}-{n}.tmp", std::process::id()),
        bytes,
    )?;
    let shared = share.map_or(Ok(()), |umask| {
        reaper_core::user_file::share_with_user_as(&tmp, umask)
    });
    if let Err(error) = shared.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(error);
    }
    File::open(dir)?.sync_all()
}

fn write_new(dir: &Path, name: impl Fn(usize) -> String, bytes: &[u8]) -> io::Result<PathBuf> {
    for index in 1..1000 {
        let path = dir.join(name(index));
        match File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free file name"))
}

/// Where annotated captures go: Reaper's media folder (private) and `~/Pictures/Screenshots`,
/// whose copies get the mode the session's `umask` gives any saved picture.
pub struct Folders {
    pub media: PathBuf,
    pub pictures: PathBuf,
    pub umask: u32,
}

impl Folders {
    pub fn current() -> Self {
        Self {
            media: pins_tray::media_dir(),
            pictures: pins_tray::pictures_dir(),
            umask: reaper_core::user_file::session_umask(),
        }
    }
}

/// Where a committed annotation landed.
#[derive(Debug, PartialEq, Eq)]
pub struct Stored {
    pub media: PathBuf,
    pub picture: PathBuf,
    pub project_id: String,
    /// Brand new in Reaper's history (a committed draft or an outside file), so Studio
    /// doesn't know it yet.
    pub fresh: bool,
}

const JOURNAL: &str = ".annotate-pending.json";
const STAGED_PNG: &str = ".annotate-pending.png";
const STAGED_BASE: &str = ".annotate-pending-base.png";

#[derive(serde::Serialize, serde::Deserialize)]
struct SaveJournal {
    media: String,
    picture: String,
    project_id: String,
    fresh: bool,
    #[serde(default)]
    project: Option<ScreenshotProject>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

struct LayeredSave<'a> {
    base: &'a [u8],
    project: ScreenshotProject,
    expected_revision: Option<u64>,
}

fn image_name(path: &Path, parent: &Path) -> Result<String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".png"))
        .context("invalid capture name")?;
    if path.parent() != Some(parent) {
        bail!("capture is outside its folder");
    }
    Ok(name.to_owned())
}

fn available_png(dir: &Path, stem: &str) -> Result<PathBuf> {
    for n in 1..1000 {
        let path = dir.join(if n == 1 {
            format!("{stem}.png")
        } else {
            format!("{stem}-{n}.png")
        });
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
    }
    bail!("no free capture name")
}

fn save_lock(folders: &Folders) -> Result<File> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folders.media)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(folders.media.join(".annotate.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn finish_journal(folders: &Folders, journal: SaveJournal) -> Result<Stored> {
    let media = folders.media.join(&journal.media);
    let picture = folders.pictures.join(&journal.picture);
    image_name(&media, &folders.media)?;
    image_name(&picture, &folders.pictures)?;
    let staged = folders.media.join(STAGED_PNG);
    let staged_base = folders.media.join(STAGED_BASE);
    let png = fs::read(&staged)?;
    let base = journal
        .project
        .as_ref()
        .map(|_| fs::read(&staged_base))
        .transpose()?;
    let links = provenance::Links {
        picture: Some(picture.clone()),
        project_id: Some(journal.project_id.clone()),
    };
    let links_json = serde_json::to_vec(&links)?;
    let publish_media = || {
        // Publish the redacted share copy before touching the source pixels.
        replace_file_as(&picture, &png, Some(folders.umask))?;
        replace_file(&media, base.as_deref().unwrap_or(&png))?;
        replace_file(&provenance::links_path(&media), &links_json)
    };
    if let Some(project) = journal.project {
        let projects = folders
            .media
            .parent()
            .context("missing data folder")?
            .join("projects");
        let expected = journal.expected_revision;
        let committed_revision = expected.unwrap_or_default().saturating_add(1);
        let project = ReaperProject::Screenshot(project);
        let already_saved = load_project(&projects, project.id()).is_ok_and(|mut current| {
            if current.revision() != committed_revision {
                return false;
            }
            current.set_revision(project.revision());
            serde_json::to_value(current).ok() == serde_json::to_value(&project).ok()
        });
        if !already_saved {
            match save_project_cas_with(&projects, &project, expected, publish_media) {
                Ok(_) => {}
                Err(error @ SaveError::Conflict { .. }) => {
                    remove_staging(folders)?;
                    return Err(error.into());
                }
                Err(error) => return Err(error.into()),
            }
        }
    } else {
        publish_media()?;
    }
    remove_staging(folders)?;
    Ok(Stored {
        media,
        picture,
        project_id: journal.project_id,
        fresh: journal.fresh,
    })
}

fn remove_staging(folders: &Folders) -> io::Result<()> {
    fs::remove_file(folders.media.join(JOURNAL))?;
    File::open(&folders.media)?.sync_all()?;
    let _ = fs::remove_file(folders.media.join(STAGED_PNG));
    let _ = fs::remove_file(folders.media.join(STAGED_BASE));
    Ok(())
}

fn recover_locked(folders: &Folders) -> Result<()> {
    match fs::read(folders.media.join(JOURNAL)) {
        Ok(bytes) => {
            finish_journal(folders, serde_json::from_slice(&bytes)?)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub fn recover_pending_save() -> Result<bool> {
    let folders = Folders::current();
    if !folders.media.join(JOURNAL).exists() {
        return Ok(false);
    }
    let _lock = save_lock(&folders)?;
    recover_locked(&folders)?;
    Ok(true)
}

fn commit_store(
    png: &[u8],
    source: &Source,
    folders: &Folders,
    stamp: &str,
    id: &str,
    layered: Option<LayeredSave<'_>>,
) -> Result<Stored> {
    let _lock = save_lock(folders)?;
    fs::create_dir_all(&folders.pictures)?;
    recover_locked(folders)?;
    let known = |path: &Option<PathBuf>| path.clone().filter(|_| !source.draft);
    let (media, fresh) = match known(&source.media) {
        Some(path) => (path, false),
        None => (available_png(&folders.media, id)?, true),
    };
    let picture = match known(&source.picture) {
        Some(path) => path,
        None => available_png(&folders.pictures, &format!("Screenshot_{stamp}"))?,
    };
    let project_id = source
        .project_id
        .clone()
        .filter(|_| !fresh)
        .or_else(|| {
            media
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| id.to_owned());
    let link = provenance::links_path(&media);
    if fs::symlink_metadata(&link).is_ok_and(|entry| !entry.is_file()) {
        bail!("capture link is not a regular file");
    }
    let media_name = image_name(&media, &folders.media)?;
    let picture_name = image_name(&picture, &folders.pictures)?;
    let (project, expected_revision) = if let Some(LayeredSave {
        base,
        mut project,
        expected_revision,
    }) = layered
    {
        project.id = project_id.clone();
        project.image_path = media.to_string_lossy().into_owned();
        project.picture_path = Some(picture.to_string_lossy().into_owned());
        replace_file(&folders.media.join(STAGED_BASE), base)?;
        (Some(project), expected_revision)
    } else {
        (None, None)
    };
    let journal = SaveJournal {
        media: media_name,
        picture: picture_name,
        project_id,
        fresh,
        project,
        expected_revision,
    };
    replace_file(&folders.media.join(STAGED_PNG), png)?;
    replace_file(&folders.media.join(JOURNAL), &serde_json::to_vec(&journal)?)?;
    finish_journal(folders, journal)
}

/// Deletes `source`'s pixels if they are an uncommitted private draft in `drafts`.
pub fn discard_draft(source: &Source, drafts: &Path) -> bool {
    if !source.draft {
        return false;
    }
    let inside = source
        .path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .zip(drafts.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    let named = source
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("reaper-annotate-draft-"));
    inside && named && fs::remove_file(&source.path).is_ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Commit {
    Copy,
    /// Saves the edit over the shot it opened on.
    Save,
    /// Saves the edit as a new screenshot and leaves the one it opened on as it was.
    SaveBeside,
    Pin,
    Studio,
}

enum Exported {
    Clipboard,
    Saved(Stored),
}

/// What a commit pressed now does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitStep {
    Run,
    /// The pixels are still decoding: remember the commit and run it when they land.
    Queue,
    Unreadable,
    /// An export is already running.
    Busy,
}

fn commit_step(decoded: bool, unreadable: bool, exporting: bool) -> CommitStep {
    if exporting {
        CommitStep::Busy
    } else if decoded {
        CommitStep::Run
    } else if unreadable {
        CommitStep::Unreadable
    } else {
        CommitStep::Queue
    }
}

/// What happens to the hidden editor once its export finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterExport {
    /// The files exist: close, which deletes a draft.
    Close,
    /// The export failed: show the window again, edits and draft intact.
    Reopen,
    /// The export failed and the window is already gone (the app quit meanwhile).
    Report,
}

fn after_export(saved: bool, window_alive: bool) -> AfterExport {
    match (saved, window_alive) {
        (true, _) => AfterExport::Close,
        (false, true) => AfterExport::Reopen,
        (false, false) => AfterExport::Report,
    }
}

fn export(
    img: &Image,
    snap: &Snapshot,
    source: &Source,
    kind: Commit,
    framed: bool,
    project: Option<ScreenshotProject>,
    mut bridge: BridgeClient,
) -> Result<Exported> {
    let raw_flat = flatten(img, snap)?;
    let flat = if framed {
        let pad = frame_pad_for(raw_flat.width(), raw_flat.height());
        frame_surface(&raw_flat, pad)?
    } else {
        raw_flat
    };
    let png = encode_png(&flat)?;
    drop(flat);
    if kind == Commit::Copy {
        pins_tray::copy_image(&png)?;
        return Ok(Exported::Clipboard);
    }
    let beside;
    let (source, project) = if kind == Commit::SaveBeside {
        beside = Source::draft(source.path.clone());
        (&beside, None)
    } else {
        (source, project)
    };
    let now = glib::DateTime::now_local()?;
    let stamp = now.format("%Y%m%d_%H%M%S")?;
    let id = format!("shot-{}{:06}", now.to_unix(), now.microsecond());
    let crop = crop_pixels(img, snap);
    let base = encode_png(&render_pixels(img, snap, false)?)?;
    let expected_revision = project.as_ref().map(|project| project.revision);
    let mut project = match project {
        Some(project) => project,
        None => ScreenshotProject {
            id: String::new(),
            revision: 0,
            title: format!("Capture {}", now.format("%H:%M")?),
            created_at: now.to_utc()?.format_iso8601()?.to_string(),
            image_path: String::new(),
            picture_path: None,
            ocr_text: None,
            width: 0,
            height: 0,
            backdrop: Default::default(),
            frame: Default::default(),
            annotations: Vec::new(),
            crop: None,
            baked_redactions: false,
        },
    };
    project.annotations = editable_annotations(snap, crop);
    project.baked_redactions |= !snap.redactions().is_empty();
    project.width = crop[2] as u32;
    project.height = crop[3] as u32;
    project.crop = None;
    project.ocr_text = None;
    let stored = commit_store(
        &png,
        source,
        &Folders::current(),
        &stamp,
        &id,
        Some(LayeredSave {
            base: &base,
            project,
            expected_revision,
        }),
    )?;
    bridge.signal_catalog_change();
    Ok(Exported::Saved(stored))
}

enum OcrOutcome {
    Copied(usize),
    Empty,
    /// The shot is an uncommitted draft and `tesseract` isn't installed. The bridge can only
    /// read Reaper's media folder, and a draft's pixels never go there before a commit.
    NeedsTesseract,
}

fn tesseract(png: &[u8]) -> Result<Option<String>> {
    let path = write_new(
        &runtime_dir(),
        |n| {
            format!(
                "{}{}-{n}.png",
                provenance::TESSERACT_SCRATCH_PREFIX,
                std::process::id()
            )
        },
        png,
    )?;
    let text = crate::ocr::read_text(&path, &crate::ocr::preferred_language());
    let _ = fs::remove_file(&path);
    text
}

/// Reads the words in the *flattened* shot — crop applied, redactions burned in — so no
/// recogniser ever sees an unredacted pixel. `local` gets the PNG bytes; when it isn't
/// available, the bridge fallback gets a private copy written into `scratch` (the bridge
/// only reads Reaper's media folder) that is deleted as soon as it answers. With no
/// `scratch` (a draft, whose pixels must stay off persistent disk) there is no fallback and
/// the answer is `None`.
fn ocr_with(
    img: &Image,
    snap: &Snapshot,
    local: impl FnOnce(&[u8]) -> Result<Option<String>>,
    bridge: impl FnOnce(&Path) -> Result<String>,
    scratch: Option<&Path>,
) -> Result<Option<(String, bool)>> {
    let png = encode_png(&flatten(img, snap)?)?;
    if let Some(text) = local(&png)? {
        return Ok(Some((text, false)));
    }
    let Some(scratch) = scratch else {
        return Ok(None);
    };
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(scratch)?;
    let tmp = write_new(scratch, |n| ocr_scratch_name(std::process::id(), n), &png)?;
    let text = bridge(&tmp);
    let _ = fs::remove_file(&tmp);
    Ok(Some((text?, true)))
}

fn ocr_scratch_name(pid: u32, n: usize) -> String {
    format!("{}{pid}-{n}.png", provenance::OCR_SCRATCH_PREFIX)
}

/// The folder the bridge fallback may use: Reaper's media folder for a committed capture,
/// none for a draft, whose pixels stay off persistent disk until a commit.
fn ocr_scratch(draft: bool, media: &Path) -> Option<&Path> {
    (!draft).then_some(media)
}

fn ocr(img: &Image, snap: &Snapshot, draft: bool, mut bridge: BridgeClient) -> Result<OcrOutcome> {
    let media = pins_tray::media_dir();
    let answer = ocr_with(
        img,
        snap,
        tesseract,
        |path| {
            bridge.refresh_token();
            bridge
                .ocr_image(&path.to_string_lossy())
                .map_err(|e| anyhow!(e))
        },
        ocr_scratch(draft, &media),
    )?;
    let Some((text, copied_by_bridge)) = answer else {
        return Ok(OcrOutcome::NeedsTesseract);
    };
    if text.is_empty() {
        return Ok(OcrOutcome::Empty);
    }
    let count = text.chars().count();
    if !copied_by_bridge {
        pins_tray::copy_text("text/plain;charset=utf-8", text)?;
    }
    Ok(OcrOutcome::Copied(count))
}

#[derive(PartialEq)]
struct ViewKey {
    blurs: Vec<(Area, Redact)>,
    visible: Area,
    size: (i32, i32),
    /// Rendered with the settled, smooth filter rather than the quick one used mid-gesture.
    smooth: bool,
}

impl ViewKey {
    /// A cached view serves `want` when it shows the same pixels at the same size, at least
    /// as smoothly: a settled render is never thrown away for a quick one.
    fn serves(&self, want: &ViewKey) -> bool {
        self.blurs == want.blurs
            && self.visible == want.visible
            && self.size == want.size
            && (self.smooth || !want.smooth)
    }
}

/// The filter that scales the picture into the preview at `ratio` device pixels per image
/// pixel: nearest from 100 % up so pixels stay crisp, bilinear while a resize, zoom or pan is
/// still moving (cheap on a 4K or very tall shot), and a smooth downscale once it settles.
fn view_filter(ratio: f64, moving: bool) -> cairo::Filter {
    if ratio >= 0.999 {
        cairo::Filter::Nearest
    } else if moving {
        cairo::Filter::Bilinear
    } else {
        cairo::Filter::Good
    }
}

/// Whether the studio's pixelate and blur grids are needed: only once a pixelate or blur
/// redaction exists (or is being drawn), or the Redact tool is out with one of those styles.
fn needs_redaction_cells<'a>(
    marks: impl IntoIterator<Item = &'a Mark>,
    tool: Tool,
    style: Redact,
) -> bool {
    (tool == Tool::Redact && style != Redact::Solid)
        || marks
            .into_iter()
            .any(|m| matches!(m.shape, Shape::Redact { style, .. } if style != Redact::Solid))
}

/// The preview well's corner radius: rounded in the floating card, square edge to edge when
/// the window is maximized.
fn well_radius(expanded: bool) -> f64 {
    if expanded {
        0.0
    } else {
        WELL_RADIUS
    }
}

/// The opaque canvas well the screenshot sits in, a step darker than the chrome around it.
pub fn well_fill(theme: GlassTheme) -> Rgba {
    match theme {
        GlassTheme::Light => Rgba::rgb8(0xe8, 0xea, 0xef, 1.0),
        GlassTheme::Dark => Rgba::rgb8(0x0b, 0x0c, 0x0f, 1.0),
    }
}

/// The hairline between the well and the chrome.
fn well_line(theme: GlassTheme) -> Rgba {
    match theme {
        GlassTheme::Light => Rgba::new(0.0, 0.0, 0.0, 0.08),
        GlassTheme::Dark => Rgba::new(1.0, 1.0, 1.0, 0.08),
    }
}

struct ViewCache {
    key: ViewKey,
    surface: cairo::ImageSurface,
    at: (f64, f64),
}

struct Fit {
    scale: f64,
    ox: f64,
    oy: f64,
    view: Area,
}

/// Keeps a pan offset inside what the zoomed content allows: none along an axis where the
/// content fits, at most half the overflow otherwise.
pub fn clamp_pan((px, py): (f64, f64), content: (f64, f64), canvas: (f64, f64)) -> (f64, f64) {
    let limit = |c: f64, v: f64| ((c - v) * 0.5).max(0.0);
    let (lx, ly) = (limit(content.0, canvas.0), limit(content.1, canvas.1));
    (px.clamp(-lx, lx), py.clamp(-ly, ly))
}

/// Zoom steps in image-pixel → device-pixel ratio; 1.0 is 100 %, every pixel crisp.
pub const ZOOM_MIN: f64 = 0.25;
pub const ZOOM_MAX: f64 = 4.0;

pub fn zoom_step(current: f64, inward: bool) -> f64 {
    const STEPS: [f64; 10] = [0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0];
    if inward {
        STEPS
            .into_iter()
            .find(|s| *s > current * 1.001)
            .unwrap_or(ZOOM_MAX)
    } else {
        STEPS
            .into_iter()
            .rev()
            .find(|s| *s < current * 0.999)
            .unwrap_or(ZOOM_MIN)
    }
}

pub fn zoom_scroll(current: f64, dy: f64, wheel: bool) -> f64 {
    let factor = if wheel {
        1.18_f64.powf(-dy)
    } else {
        (-dy * 0.012).exp()
    };
    let next = current * factor;
    if next < current {
        next.max(ZOOM_MIN.min(current))
    } else {
        next.min(ZOOM_MAX.max(current))
    }
}

type Redactions = Vec<(Area, Redact)>;

struct Grab {
    index: usize,
    original: Mark,
    handle: Option<Handle>,
}

fn mark_active(btn: &Button, on: bool) {
    if on {
        btn.add_css_class("is-active");
    } else {
        btn.remove_css_class("is-active");
    }
}

thread_local! {
    static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
}

fn next_token() -> u64 {
    NEXT_TOKEN.with(|t| {
        let v = t.get();
        t.set(v.wrapping_add(1).max(1));
        v
    })
}

struct Editor {
    app: Application,
    client: Rc<RefCell<BridgeClient>>,
    project: Option<ScreenshotProject>,
    initial: Snapshot,
    source: Source,
    win: ApplicationWindow,
    canvas: DrawingArea,
    dims: Cell<(i32, i32)>,
    image: RefCell<Option<Arc<Image>>>,
    history: RefCell<History>,
    tool: Cell<Tool>,
    tool_locked: Cell<bool>,
    color: Rc<Cell<usize>>,
    size: Cell<Size>,
    font: Cell<TextFont>,
    pill: Cell<bool>,
    redact: Cell<Redact>,
    draft: RefCell<Option<Mark>>,
    selected: Cell<Option<usize>>,
    hover: Cell<Option<usize>>,
    grab: RefCell<Option<Grab>>,
    preview: RefCell<Option<(usize, Mark)>>,
    /// A redaction mid nudge-burst: kept out of the cached redacted base and drawn live.
    nudging: Cell<Option<usize>>,
    nudge_gen: Cell<u64>,
    editing: Cell<Option<usize>>,
    discard_text: Cell<bool>,
    discard_prompt: Cell<Option<Instant>>,
    close_after_action: Cell<bool>,
    cursor: Cell<&'static str>,
    drag_from: Cell<Option<(f64, f64)>>,
    pending_crop: Cell<Option<Area>>,
    typing: Cell<bool>,
    text_at: Cell<(f64, f64)>,
    zoom: Cell<Option<f64>>,
    pan: Cell<(f64, f64)>,
    pan_from: Cell<Option<(f64, f64)>>,
    space_down: Cell<bool>,
    pointer: Cell<(f64, f64)>,
    base: RefCell<Option<(Redactions, cairo::ImageSurface)>>,
    /// The studio's redaction grids for the open picture, made on first need.
    cells: RefCell<Option<Rc<RedactionCells>>>,
    view_cache: RefCell<Option<ViewCache>>,
    /// A resize, zoom or pan is still moving: the preview scales quickly until it settles.
    moving: Rc<Cell<bool>>,
    settle_gen: Rc<Cell<u64>>,
    status: Label,
    status_pill: Revealer,
    last_hint: Cell<&'static str>,
    dims_label: Label,
    zoom_label: Label,
    status_gen: Rc<Cell<u64>>,
    tools: Vec<(Tool, Button)>,
    lock_btn: Button,
    lock_view: IconView,
    swatches: Vec<DrawingArea>,
    fonts: Vec<(TextFont, Button)>,
    font_row: Revealer,
    pill_btn: Button,
    redacts: Vec<(Redact, Button)>,
    redact_row: Revealer,
    size_label: Label,
    undo_btn: Button,
    redo_btn: Button,
    apply_btn: Button,
    expand_view: IconView,
    expanded: Cell<bool>,
    text_pop: Popover,
    text_entry: TextView,
    /// Matches the token the window was opened with until it closes; late decodes check it.
    live: Cell<u64>,
    /// A commit pressed before the pixels finished decoding; it runs when they land.
    queued: Cell<Option<Commit>>,
    /// The pixels couldn't be decoded, so nothing can be committed.
    unreadable: Cell<bool>,
    /// An export is running with the window hidden; it closes the window only on success.
    exporting: Cell<bool>,
    framed: Cell<bool>,
    frame_btn: Button,
    crop_aspect: Cell<CropAspect>,
    aspects: Vec<(CropAspect, Button)>,
    aspect_row: Revealer,
    /// The magnifier follows the pointer even when nothing is being dragged (Z).
    loupe: Cell<bool>,
    /// Where a freehand stroke's ink actually is: the lazy brush, trailing the pointer.
    brush: Cell<Option<(f64, f64)>>,
    keys_sheet: Revealer,
}

impl Editor {
    fn theme(&self) -> GlassTheme {
        crate::current_theme()
    }

    fn alive(&self, token: u64) -> bool {
        token != 0 && self.live.get() == token
    }

    fn device_scale(&self) -> f64 {
        self.win.surface().map_or(1.0, |s| s.scale()).max(1.0)
    }

    fn is_expanded(&self) -> bool {
        self.win.is_maximized() || self.expanded.get()
    }

    /// The preview is mid-gesture: scale it quickly now, smoothly once nothing has moved for
    /// `SETTLE`.
    fn mark_moving(&self) {
        self.moving.set(true);
        let generation = self.settle_gen.get().wrapping_add(1);
        self.settle_gen.set(generation);
        let settle_gen = Rc::clone(&self.settle_gen);
        let moving = Rc::clone(&self.moving);
        let canvas = self.canvas.downgrade();
        glib::timeout_add_local_once(SETTLE, move || {
            if settle_gen.get() != generation {
                return;
            }
            moving.set(false);
            if let Some(canvas) = canvas.upgrade() {
                canvas.queue_draw();
            }
        });
    }

    /// Puts freshly decoded pixels in, dropping every surface made from the previous ones.
    fn set_image(&self, img: Arc<Image>) {
        self.view_cache.borrow_mut().take();
        self.base.borrow_mut().take();
        self.cells.borrow_mut().take();
        self.dims.set((img.width, img.height));
        *self.image.borrow_mut() = Some(img);
    }

    fn wants_cells(&self) -> bool {
        let history = self.history.borrow();
        let draft = self.draft.borrow();
        let preview = self.preview.borrow();
        needs_redaction_cells(
            history
                .current()
                .marks
                .iter()
                .chain(draft.as_ref())
                .chain(preview.as_ref().map(|(_, m)| m)),
            self.tool.get(),
            self.redact.get(),
        )
    }

    fn view(&self) -> Area {
        let (w, h) = self.dims.get();
        self.history
            .borrow()
            .current()
            .crop
            .unwrap_or_else(|| Area::full(w, h))
    }

    fn canvas_size(&self) -> (f64, f64) {
        (
            f64::from(self.canvas.width().max(1)),
            f64::from(self.canvas.height().max(1)),
        )
    }

    fn fit_scale(&self) -> f64 {
        let (cw, ch) = self.canvas_size();
        let view = self.view();
        (cw / view.w.max(1.0))
            .min(ch / view.h.max(1.0))
            .min(1.0 / self.device_scale())
            .max(1e-3)
    }

    fn fit(&self) -> Fit {
        let (cw, ch) = self.canvas_size();
        let view = self.view();
        let dev = self.device_scale();
        let scale = self
            .zoom
            .get()
            .map_or_else(|| self.fit_scale(), |z| z / dev);
        let content = (view.w * scale, view.h * scale);
        let (px, py) = clamp_pan(self.pan.get(), content, (cw, ch));
        let snap = |v: f64| (v * dev).round() / dev;
        Fit {
            scale,
            ox: snap((cw - content.0) * 0.5 + px),
            oy: snap((ch - content.1) * 0.5 + py),
            view,
        }
    }

    fn to_image(&self, x: f64, y: f64) -> (f64, f64) {
        let f = self.fit();
        let v = f.view;
        (
            (v.x + (x - f.ox) / f.scale).clamp(v.x, v.x + v.w),
            (v.y + (y - f.oy) / f.scale).clamp(v.y, v.y + v.h),
        )
    }

    /// Zoom (device ratio, `None` = fit) keeping the image point under `anchor` still.
    fn set_zoom(&self, zoom: Option<f64>, anchor: Option<(f64, f64)>) {
        let (cw, ch) = self.canvas_size();
        let anchor = anchor.unwrap_or((cw * 0.5, ch * 0.5));
        let before = self.fit();
        let at = (
            before.view.x + (anchor.0 - before.ox) / before.scale,
            before.view.y + (anchor.1 - before.oy) / before.scale,
        );
        self.zoom.set(zoom.map(|z| z.clamp(ZOOM_MIN, ZOOM_MAX)));
        if zoom.is_none() {
            self.pan.set((0.0, 0.0));
        } else {
            let scale = self.fit().scale;
            let view = before.view;
            let content = (view.w * scale, view.h * scale);
            let centred = ((cw - content.0) * 0.5, (ch - content.1) * 0.5);
            let want = (
                anchor.0 - (at.0 - view.x) * scale,
                anchor.1 - (at.1 - view.y) * scale,
            );
            self.pan.set(clamp_pan(
                (want.0 - centred.0, want.1 - centred.1),
                content,
                (cw, ch),
            ));
        }
        self.sync_zoom();
        self.canvas.queue_draw();
    }

    fn current_zoom(&self) -> f64 {
        self.fit().scale * self.device_scale()
    }

    fn zoom_by(&self, inward: bool, anchor: Option<(f64, f64)>) {
        let now = self.current_zoom();
        let next = zoom_step(now, inward);
        if inward == (next > now) {
            self.set_zoom(Some(next), anchor);
        }
    }

    fn zoom_smoothly(&self, dy: f64, wheel: bool) {
        let now = self.current_zoom();
        let next = zoom_scroll(now, dy, wheel);
        if (next - now).abs() > 1e-6 {
            self.mark_moving();
            self.set_zoom(Some(next), Some(self.pointer.get()));
        }
    }

    fn pan_by(&self, dx: f64, dy: f64) {
        if self.zoom.get().is_none() {
            return;
        }
        let f = self.fit();
        let content = (f.view.w * f.scale, f.view.h * f.scale);
        let (px, py) = self.pan.get();
        self.pan
            .set(clamp_pan((px + dx, py + dy), content, self.canvas_size()));
        self.mark_moving();
        self.canvas.queue_draw();
    }

    fn sync_zoom(&self) {
        let pct = (self.current_zoom() * 100.0).round();
        self.zoom_label.set_text(&if self.zoom.get().is_none() {
            format!("Fit · {pct:.0}%")
        } else {
            format!("{pct:.0}%")
        });
    }

    fn color(&self) -> Rgba {
        SWATCHES
            .get(self.color.get())
            .map_or(SWATCHES[0].1, |s| s.1)
    }

    /// Shows `text` in the pill over the bottom of the preview, whole at any window width,
    /// for `for_ms` (or until the next message).
    fn say(&self, text: &str, for_ms: Option<u64>) {
        self.status.set_text(text);
        self.status_pill.set_reveal_child(true);
        let generation = self.status_gen.get().wrapping_add(1);
        self.status_gen.set(generation);
        let Some(ms) = for_ms else {
            return;
        };
        let pill = self.status_pill.downgrade();
        let gen = Rc::clone(&self.status_gen);
        glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(pill) = pill.upgrade().filter(|_| gen.get() == generation) {
                pill.set_reveal_child(false);
            }
        });
    }

    /// The hint for what the pointer will do now, shown briefly when it changes: a new tool,
    /// a new kind of selection, the editor opening. Drawing mark after mark stays quiet.
    fn say_hint(&self) {
        let hint = match self.selected_shape(|s| matches!(s, Shape::Text { .. })) {
            Some(true) => "F2 edits text · Ctrl+D duplicates · Tab cycles · Del removes",
            Some(false) => {
                "Drag handles to resize · Arrows move · Alt+arrows resize · Ctrl+D duplicates"
            }
            None => self.tool.get().status(),
        };
        if self.last_hint.replace(hint) != hint {
            self.say(hint, Some(HINT_MS));
        }
    }

    /// The studio's unit for the picture as it will be saved: the crop, once there is one.
    fn unit(&self) -> f64 {
        let (w, h) = self.dims.get();
        let crop = self
            .history
            .try_borrow()
            .ok()
            .and_then(|h| h.current().crop)
            .and_then(|c| c.pixels(w, h));
        match crop {
            Some([_, _, cw, ch]) => unit_for(cw, ch),
            None => unit_for(w, h),
        }
    }

    fn tolerance(&self) -> f64 {
        6.0 / self.fit().scale
    }

    fn to_screen(&self, f: &Fit, (x, y): (f64, f64)) -> (f64, f64) {
        (
            f.ox + (x - f.view.x) * f.scale,
            f.oy + (y - f.view.y) * f.scale,
        )
    }

    fn selected_shape<T>(&self, test: impl Fn(&Shape) -> T) -> Option<T> {
        let i = self.selected.get()?;
        self.history
            .borrow()
            .current()
            .marks
            .get(i)
            .map(|m| test(&m.shape))
    }

    fn shown(&self, index: usize) -> Option<Mark> {
        if let Some((i, m)) = self.preview.borrow().as_ref() {
            if *i == index {
                return Some(m.clone());
            }
        }
        self.history.borrow().current().marks.get(index).cloned()
    }

    fn set_cursor(&self, name: &'static str) {
        if self.cursor.replace(name) != name {
            self.canvas.set_cursor_from_name(Some(name));
        }
    }

    fn select(&self, index: Option<usize>) {
        self.selected.set(index);
        if let Some(mark) =
            index.and_then(|i| self.history.borrow().current().marks.get(i).cloned())
        {
            match mark.shape {
                Shape::Redact { style, .. } => self.redact.set(style),
                Shape::Text { font, pill, .. } => {
                    self.font.set(font);
                    self.pill.set(pill);
                }
                _ => {}
            }
            if !matches!(mark.shape, Shape::Redact { .. } | Shape::Image { .. }) {
                if let Some(c) = SWATCHES.iter().position(|s| s.1 == mark.color) {
                    self.color.set(c);
                }
                self.size.set(mark.size);
            }
        }
        self.say_hint();
        self.sync();
    }

    fn apply(&self, style: Restyle) {
        match style {
            Restyle::Color(c) => {
                if let Some(i) = SWATCHES.iter().position(|s| s.1 == c) {
                    self.color.set(i);
                }
            }
            Restyle::Size(s) => self.size.set(s),
            Restyle::Font(f) => self.font.set(f),
            Restyle::Pill(on) => self.pill.set(on),
            Restyle::Redact(r) => self.redact.set(r),
        }
        match self.selected.get() {
            Some(i) => self.edit(|h| h.restyle(i, style)),
            None => self.sync(),
        }
    }

    fn delete_selected(&self) {
        if let Some(i) = self.selected.take() {
            self.hover.set(None);
            self.edit(|h| h.remove(i));
            self.say_hint();
        }
    }

    fn duplicate_selected(&self) {
        let Some(i) = self.selected.get() else {
            return;
        };
        let Some(mut mark) = self.history.borrow().current().marks.get(i).cloned() else {
            return;
        };
        let shift = 16.0 / self.fit().scale;
        mark.shape.translate(shift, shift);
        let mut next = 0;
        self.edit(|h| {
            h.push(mark);
            next = h.current().marks.len().saturating_sub(1);
            true
        });
        self.tool.set(Tool::Select);
        self.select(Some(next));
    }

    fn auto_redact_secrets(self: &Rc<Self>) {
        let path = self.source.path.clone();
        if !path.is_file() {
            self.say("Source image unavailable for auto-redact", Some(HINT_MS));
            return;
        }
        self.say("Scanning for secrets…", Some(HINT_MS));
        let weak = Rc::downgrade(self);
        let token = self.live.get();
        let busy = crate::BusyGuard::new();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                std::process::Command::new("tesseract")
                    .arg(&path)
                    .arg("stdout")
                    .arg("--psm")
                    .arg("6")
                    .arg("tsv")
                    .env("OMP_THREAD_LIMIT", "1")
                    .env("OPENBLAS_NUM_THREADS", "1")
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
            })
            .await;
            drop(busy);
            let Some(ed) = weak.upgrade().filter(|ed| ed.alive(token)) else {
                return;
            };
            let Ok(Ok(out)) = result else {
                ed.say(
                    "Install tesseract for one-click secret redaction",
                    Some(HINT_MS),
                );
                return;
            };
            if !out.status.success() {
                ed.say("Could not scan image text for secrets", Some(HINT_MS));
                return;
            }
            let tsv = String::from_utf8_lossy(&out.stdout);
            let boxes = parse_tesseract_secret_boxes(&tsv, 6.0);
            if boxes.is_empty() {
                ed.say("No secrets detected", Some(HINT_MS));
                return;
            }
            let style = ed.redact.get();
            let color = SWATCHES.get(ed.color.get()).map_or(SWATCHES[0].1, |s| s.1);
            let size = ed.size.get();
            let count = boxes.len();
            ed.edit(|h| {
                h.commit(|s| {
                    for area in boxes {
                        s.marks.push(Mark {
                            shape: Shape::Redact { area, style },
                            color,
                            size,
                        });
                    }
                })
            });
            ed.say(
                &format!(
                    "Redacted {count} secret{} · Ctrl+Z to undo",
                    if count == 1 { "" } else { "s" }
                ),
                Some(HINT_MS),
            );
        });
    }

    fn toggle_tool_lock(&self) {
        let locked = !self.tool_locked.get();
        self.tool_locked.set(locked);
        self.say(
            if locked {
                "Keep tool active · draw repeatedly (Q switches to auto-select)"
            } else {
                "Auto-select on · returns to Select after each shape (Q to keep tool)"
            },
            Some(2200),
        );
        self.sync();
    }

    fn nudge(self: &Rc<Self>, dx: f64, dy: f64) {
        let Some(i) = self.selected.get() else {
            return;
        };
        self.edit(|h| h.nudge(i, dx, dy));
        if self.selected_shape(|s| matches!(s, Shape::Redact { .. })) != Some(true) {
            return;
        }
        self.nudging.set(Some(i));
        let generation = self.nudge_gen.get().wrapping_add(1);
        self.nudge_gen.set(generation);
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(NUDGE_BURST, move || {
            if let Some(ed) = weak.upgrade() {
                if ed.nudge_gen.get() == generation && ed.nudging.take().is_some() {
                    ed.canvas.queue_draw();
                }
            }
        });
    }

    fn step_history(&self, redo: bool) {
        self.selected.set(None);
        self.hover.set(None);
        self.edit(|h| if redo { h.redo() } else { h.undo() });
        self.say_hint();
    }

    fn grip_at(&self, p: (f64, f64)) -> Option<(usize, Mark, Handle)> {
        let i = self.selected.get()?;
        let mark = self.history.borrow().current().marks.get(i).cloned()?;
        let reach = 14.0 / self.fit().scale;
        let (handle, _) = mark
            .handles()
            .into_iter()
            .find(|(_, q)| (q.0 - p.0).hypot(q.1 - p.1) <= reach)?;
        Some((i, mark, handle))
    }

    fn pick(&self, p: (f64, f64), force_any: bool) -> Option<usize> {
        let tool = self.tool.get();
        hit_test_by(
            &self.history.borrow().current().marks,
            p,
            self.unit(),
            self.tolerance(),
            |m| force_any || tool.picks(&m.shape),
        )
    }

    fn begin_grab(&self, p: (f64, f64), force_select: bool, clone_drag: bool) -> bool {
        if self.typing.get() {
            return false;
        }
        if let Some((index, original, handle)) = self.grip_at(p) {
            *self.grab.borrow_mut() = Some(Grab {
                index,
                original,
                handle: Some(handle),
            });
            return true;
        }
        let picked = self
            .pick(p, force_select)
            .and_then(|i| Some((i, self.history.borrow().current().marks.get(i)?.clone())));
        let Some((mut index, original)) = picked else {
            if self.selected.get().is_some() {
                self.select(None);
            }
            return false;
        };
        if clone_drag {
            let copy = original.clone();
            self.edit(|h| {
                h.push(copy);
                index = h.current().marks.len().saturating_sub(1);
                true
            });
        }
        *self.grab.borrow_mut() = Some(Grab {
            index,
            original,
            handle: None,
        });
        self.select(Some(index));
        true
    }

    fn hover_at(&self, x: f64, y: f64) {
        let tool = self.tool.get();
        let idle = self.grab.borrow().is_none() && !self.space_down.get() && !self.typing.get();
        if !idle || self.image.borrow().is_none() {
            if self.hover.take().is_some() {
                self.canvas.queue_draw();
            }
            return;
        }
        let p = self.to_image(x, y);
        if let Some((_, _, handle)) = self.grip_at(p) {
            let cursor = match handle {
                Handle::Corner(0 | 3) => "nwse-resize",
                Handle::Corner(_) => "nesw-resize",
                _ => "crosshair",
            };
            self.set_cursor(cursor);
            return;
        }
        if !matches!(tool, Tool::Select | Tool::Text) {
            if self.hover.take().is_some() {
                self.canvas.queue_draw();
            }
            self.set_cursor(tool.cursor());
            return;
        }
        let hit = self.pick(p, false);
        if self.hover.replace(hit) != hit {
            self.canvas.queue_draw();
        }
        self.set_cursor(if hit.is_some() { "move" } else { tool.cursor() });
    }

    fn say_dims(&self) {
        let v = self.view();
        self.dims_label
            .set_text(&format!("{} × {}", v.w.round(), v.h.round()));
    }

    fn sync(&self) {
        let tool = self.tool.get();
        for (t, btn) in &self.tools {
            if *t == tool {
                btn.add_css_class("is-active");
            } else {
                btn.remove_css_class("is-active");
            }
        }
        let locked = self.tool_locked.get();
        mark_active(&self.lock_btn, locked);
        self.lock_view
            .set_icon(if locked { Icon::Lock } else { Icon::Unlock });
        for (f, btn) in &self.fonts {
            mark_active(btn, *f == self.font.get());
        }
        mark_active(&self.pill_btn, self.pill.get());
        for (r, btn) in &self.redacts {
            mark_active(btn, *r == self.redact.get());
        }
        let picked = self.selected_shape(|s| match s {
            Shape::Text { .. } => Some(Tool::Text),
            Shape::Redact { .. } => Some(Tool::Redact),
            _ => None,
        });
        let context = picked.flatten().unwrap_or(tool);
        self.font_row.set_reveal_child(context == Tool::Text);
        self.redact_row.set_reveal_child(context == Tool::Redact);
        self.aspect_row.set_reveal_child(context == Tool::Crop);
        for (a, btn) in &self.aspects {
            mark_active(btn, *a == self.crop_aspect.get());
        }
        for s in &self.swatches {
            s.queue_draw();
        }
        self.size_label.set_text(self.size.get().label());
        let history = self.history.borrow();
        self.undo_btn.set_sensitive(history.can_undo());
        self.redo_btn.set_sensitive(history.can_redo());
        drop(history);
        self.apply_btn
            .set_visible(self.pending_crop.get().is_some());
        self.set_cursor(if self.space_down.get() {
            "grab"
        } else {
            tool.cursor()
        });
        let expanded = self.is_expanded();
        self.expand_view.set_icon(if expanded {
            Icon::Restore
        } else {
            Icon::Maximize
        });
        if expanded {
            self.win.add_css_class("is-maximized");
        } else {
            self.win.remove_css_class("is-maximized");
        }
        self.sync_zoom();
        self.canvas.queue_draw();
    }

    fn set_tool(self: &Rc<Self>, tool: Tool) {
        if tool == Tool::Image {
            self.choose_image();
            return;
        }
        if tool != Tool::Crop {
            self.pending_crop.set(None);
        }
        let keep = tool == Tool::Select
            || (tool == Tool::Text
                && self.selected_shape(|s| matches!(s, Shape::Text { .. })) == Some(true));
        if !keep {
            self.selected.set(None);
        }
        self.hover.set(None);
        self.tool.set(tool);
        self.say_hint();
        self.sync();
    }

    fn edit(&self, f: impl FnOnce(&mut History) -> bool) {
        self.discard_prompt.set(None);
        self.nudging.set(None);
        let view = self.view();
        let changed = f(&mut self.history.borrow_mut());
        if changed {
            self.pending_crop.set(None);
            if self.view() != view {
                self.pan.set((0.0, 0.0));
            }
            let len = self.history.borrow().current().marks.len();
            if self.selected.get().is_some_and(|i| i >= len) {
                self.selected.set(None);
            }
            if self.hover.get().is_some_and(|i| i >= len) {
                self.hover.set(None);
            }
            self.say_dims();
        }
        self.sync();
    }

    /// Picks a crop shape; a fixed one frames the largest box of that shape at once, inside
    /// the frame already drawn or the whole view.
    fn set_aspect(self: &Rc<Self>, aspect: CropAspect) {
        self.crop_aspect.set(aspect);
        if self.tool.get() != Tool::Crop {
            self.set_tool(Tool::Crop);
        }
        if let (Some(ratio), true) = (aspect.ratio(), self.image.borrow().is_some()) {
            let within = self.pending_crop.get().unwrap_or_else(|| self.view());
            self.pending_crop.set(Some(centered_aspect(within, ratio)));
        }
        self.say(
            &format!("Crop {} · Enter applies · Shift+C cycles", aspect.label()),
            Some(HINT_MS),
        );
        self.sync();
    }

    /// The crop frame a drag from `a` to `b` draws, in the current aspect, inside the view.
    fn crop_drag(&self, a: (f64, f64), b: (f64, f64)) -> Area {
        match self.crop_aspect.get().ratio() {
            Some(ratio) => aspect_area(a, b, ratio, Some(self.view())),
            None => Area::between(a, b),
        }
    }

    fn toggle_loupe(&self) {
        let on = !self.loupe.get();
        self.loupe.set(on);
        self.say(
            if on {
                "Magnifier on · Z hides it"
            } else {
                "Magnifier off · it still shows while you draw"
            },
            Some(1800),
        );
        self.canvas.queue_draw();
    }

    fn toggle_keys(&self) {
        let show = !self.keys_sheet.reveals_child();
        self.keys_sheet.set_reveal_child(show);
        self.keys_sheet.set_can_target(show);
    }

    /// Opens a picture from disk and places it on the shot.
    fn choose_image(self: &Rc<Self>) {
        if self.image.borrow().is_none() {
            return;
        }
        let filter = gtk4::FileFilter::new();
        filter.set_name(Some("Images"));
        for mime in ["image/png", "image/jpeg", "image/webp"] {
            filter.add_mime_type(mime);
        }
        let filters = gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        let dialog = gtk4::FileDialog::builder()
            .title("Insert Image")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let weak = Rc::downgrade(self);
        let token = self.live.get();
        dialog.open(Some(&self.win), gio::Cancellable::NONE, move |picked| {
            let Some(path) = picked.ok().and_then(|file| file.path()) else {
                return;
            };
            let Some(ed) = weak.upgrade().filter(|ed| ed.alive(token)) else {
                return;
            };
            let max_side = ed.max_inserted_side();
            ed.place_from(move || load_inserted(&Image::load(&path)?, max_side));
        });
    }

    /// Ctrl+V: the image on the clipboard, placed on the shot.
    fn paste_image(self: &Rc<Self>) {
        if self.image.borrow().is_none() {
            return;
        }
        let clipboard = WidgetExt::display(&self.win).clipboard();
        let weak = Rc::downgrade(self);
        let token = self.live.get();
        glib::spawn_future_local(async move {
            let texture = clipboard.read_texture_future().await;
            let Some(ed) = weak.upgrade().filter(|ed| ed.alive(token)) else {
                return;
            };
            let Ok(Some(texture)) = texture else {
                ed.say("Nothing to paste · copy an image first", Some(2400));
                return;
            };
            let png = texture.save_to_png_bytes();
            let max_side = ed.max_inserted_side();
            ed.place_from(move || {
                let surface =
                    cairo::ImageSurface::create_from_png(&mut io::Cursor::new(png.as_ref()))?;
                load_inserted(&Image::from_surface(&surface)?, max_side)
            });
        });
    }

    fn max_inserted_side(&self) -> i32 {
        let (w, h) = self.dims.get();
        w.max(h).max(64)
    }

    /// Decodes a picture off the main thread, then places it centred in the view at no more
    /// than half the view, selected so it can be moved and sized at once.
    fn place_from(self: &Rc<Self>, decode: impl FnOnce() -> Result<Image> + Send + 'static) {
        let weak = Rc::downgrade(self);
        let token = self.live.get();
        let busy = crate::BusyGuard::new();
        glib::spawn_future_local(async move {
            let decoded = gio::spawn_blocking(decode).await;
            drop(busy);
            let Some(ed) = weak.upgrade().filter(|ed| ed.alive(token)) else {
                return;
            };
            let Ok(Ok(img)) = decoded else {
                ed.say("Couldn't read that image", Some(2400));
                return;
            };
            let area = placed_area(&img, ed.view());
            let mark = Mark {
                shape: Shape::Image {
                    area,
                    pixels: Inserted(Arc::new(img)),
                },
                color: ed.color(),
                size: ed.size.get(),
            };
            ed.tool.set(Tool::Select);
            ed.edit(|h| {
                h.push(mark);
                true
            });
            let last = ed.history.borrow().current().marks.len().checked_sub(1);
            ed.select(last);
            ed.say(
                "Drag to move · corners resize · Shift frees the shape",
                Some(HINT_MS),
            );
        });
    }

    /// The magnifier: a round loupe beside the pointer showing the pixels under it, with a
    /// pixel grid once each pixel is big enough to see.
    fn draw_loupe(
        &self,
        cr: &cairo::Context,
        img: &Image,
        f: &Fit,
        (cw, ch): (f64, f64),
    ) -> Result<()> {
        let (px, py) = self.pointer.get();
        if px < 0.0 || py < 0.0 || px > cw || py > ch {
            return Ok(());
        }
        let at = self.to_image(px, py);
        let view = self.view();
        if !view.contains(at, 0.0) {
            return Ok(());
        }
        let r = LOUPE_RADIUS;
        let gap = r + LOUPE_GAP;
        let cx = if px + gap + r > cw - 6.0 {
            px - gap
        } else {
            px + gap
        };
        let cy = if py - gap - r < 6.0 {
            py + gap
        } else {
            py - gap
        };
        let zoom = (f.scale * LOUPE_ZOOM).clamp(2.0, 48.0);
        let base = self.redacted_base(img, &self.base_redactions())?;
        cr.save()?;
        cr.new_sub_path();
        cr.arc(cx, cy + 2.0, r + 1.5, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.22);
        cr.fill()?;
        cr.new_sub_path();
        cr.arc(cx, cy, r, 0.0, TAU);
        cr.clip();
        cr.set_source_rgb(0.08, 0.08, 0.1);
        cr.paint()?;
        cr.save()?;
        cr.translate(cx, cy);
        cr.scale(zoom, zoom);
        cr.translate(-at.0, -at.1);
        cr.set_source_surface(&base, 0.0, 0.0)?;
        cr.source().set_filter(cairo::Filter::Nearest);
        cr.paint()?;
        let unit = self.unit();
        for mark in &self.history.borrow().current().marks {
            if !matches!(mark.shape, Shape::Redact { .. }) {
                draw_mark(cr, mark, unit)?;
            }
        }
        if let Some(mark) = self.draft.borrow().as_ref() {
            draw_mark(cr, mark, unit)?;
        }
        if zoom >= LOUPE_GRID_FROM {
            let reach = r / zoom + 1.0;
            cr.set_line_width(1.0 / zoom);
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.22);
            let (x0, x1) = ((at.0 - reach).floor(), (at.0 + reach).ceil());
            let (y0, y1) = ((at.1 - reach).floor(), (at.1 + reach).ceil());
            let mut x = x0;
            while x <= x1 {
                cr.move_to(x, y0);
                cr.line_to(x, y1);
                x += 1.0;
            }
            let mut y = y0;
            while y <= y1 {
                cr.move_to(x0, y);
                cr.line_to(x1, y);
                y += 1.0;
            }
            cr.stroke()?;
        }
        cr.restore()?;
        for (width, alpha, grey) in [(3.0, 0.45, 0.0), (1.0, 0.95, 1.0)] {
            cr.set_line_width(width);
            cr.set_source_rgba(grey, grey, grey, alpha);
            for (dx, dy) in [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                cr.move_to(cx + dx * 4.0, cy + dy * 4.0);
                cr.line_to(cx + dx * 14.0, cy + dy * 14.0);
            }
            cr.stroke()?;
        }
        cr.reset_clip();
        cr.new_sub_path();
        cr.arc(cx, cy, r, 0.0, TAU);
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
        cr.set_line_width(2.0);
        cr.stroke()?;
        cr.new_sub_path();
        cr.arc(cx, cy, r - 0.5, 0.0, TAU);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
        cr.set_line_width(1.0);
        cr.stroke()?;
        cr.restore()?;
        Ok(())
    }

    /// The loupe shows while a drawing tool, the crop frame or a handle is being dragged,
    /// and on hover when Z turned it on.
    fn wants_loupe(&self) -> bool {
        if self.typing.get() || self.space_down.get() || self.pan_from.get().is_some() {
            return false;
        }
        let drawing = self.drag_from.get().is_some() && self.tool.get() != Tool::Select;
        let resizing = self
            .grab
            .borrow()
            .as_ref()
            .is_some_and(|grab| grab.handle.is_some());
        drawing || resizing || self.loupe.get()
    }

    fn apply_crop(&self) {
        let Some(c) = self.pending_crop.take() else {
            return;
        };
        let c = c.intersect(self.view());
        if c.w >= 2.0 && c.h >= 2.0 {
            self.edit(|h| {
                h.set_crop(Some(c));
                true
            });
        } else {
            self.sync();
        }
    }

    fn toggle_frame(self: &Rc<Self>) {
        let next = !self.framed.get();
        self.framed.set(next);
        mark_active(&self.frame_btn, next);
        self.say(
            if next {
                "Frame on: exports get a studio backdrop, rounded corners and a shadow (G)"
            } else {
                "Frame off: exports the plain screenshot (G)"
            },
            Some(2200),
        );
    }

    fn toggle_maximized(&self) {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            if let Some(is_max) = hypr::toggle_maximize_own_window(WINDOW_TITLE) {
                self.expanded.set(is_max);
                self.sync();
                return;
            }
        }
        if self.win.is_maximized() {
            self.expanded.set(false);
            self.win.unmaximize();
        } else {
            self.expanded.set(true);
            self.win.maximize();
        }
        self.sync();
    }

    fn close(&self) {
        self.close_after_action.set(true);
        self.discard_text.set(true);
        self.text_pop.popdown();
        self.win.close();
    }

    /// Called once, when the window closes for any reason (×, Esc, Super+Q, a commit):
    /// drops the pixels, invalidates late callbacks and deletes an uncommitted draft.
    fn shutdown(&self) {
        self.live.set(0);
        self.discard_text.set(true);
        self.text_pop.popdown();
        self.view_cache.borrow_mut().take();
        self.base.borrow_mut().take();
        self.cells.borrow_mut().take();
        self.image.borrow_mut().take();
        self.draft.borrow_mut().take();
        self.grab.borrow_mut().take();
        self.preview.borrow_mut().take();
        *self.history.borrow_mut() = History::default();
        self.settle_gen.set(self.settle_gen.get().wrapping_add(1));
        prune_inserted_surfaces();
        discard_draft(&self.source, &runtime_dir());
    }

    /// The pixels and the edits, with a still-pending crop frame folded in.
    fn job(&self) -> Option<(Arc<Image>, Snapshot)> {
        let img = self.image.borrow().clone()?;
        let snap = self
            .history
            .borrow()
            .current()
            .with_pending(self.pending_crop.get(), self.view());
        Some((img, snap))
    }

    /// Flattens at full resolution in the background with the window hidden. The window
    /// closes, and an uncommitted draft is deleted with it, only once the files exist; a
    /// failed export brings the window back with every edit intact.
    fn finish(self: &Rc<Self>, kind: Commit) {
        self.text_pop.popdown();
        let job = self.job();
        match commit_step(job.is_some(), self.unreadable.get(), self.exporting.get()) {
            CommitStep::Busy => return,
            CommitStep::Unreadable => {
                self.say("Couldn't read this screenshot", None);
                return;
            }
            CommitStep::Queue => {
                self.queued.set(Some(kind));
                self.say("Still loading…", None);
                return;
            }
            CommitStep::Run => {}
        }
        let Some((img, snap)) = job else {
            return;
        };
        self.queued.set(None);
        self.exporting.set(true);
        self.text_pop.popdown();
        self.win.set_visible(false);
        let source = self.source.clone();
        let project = self.project.clone();
        let bridge = self.client.borrow().clone();
        let framed = self.framed.get();
        let busy = crate::BusyGuard::new();
        let token = self.live.get();
        let ed = Rc::clone(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                export(&img, &snap, &source, kind, framed, project, bridge)
            })
            .await;
            drop(busy);
            ed.exporting.set(false);
            if let Some(ui) = crate::ui() {
                ui.tray.refresh();
            }
            crate::notify_captures_changed();
            let app = ed.app.clone();
            let done = match result {
                Ok(Ok(done)) => Some(done),
                Ok(Err(error)) => {
                    eprintln!("reaper-overlay: annotate export failed: {error:#}");
                    None
                }
                Err(_) => {
                    eprintln!("reaper-overlay: annotate export stopped unexpectedly");
                    None
                }
            };
            match after_export(done.is_some(), ed.alive(token)) {
                AfterExport::Reopen => {
                    ed.win.present();
                    let message = if kind == Commit::Copy {
                        "Couldn't copy. Your edits are still here"
                    } else {
                        "Couldn't save. Your edits are still here"
                    };
                    ed.say(message, Some(4000));
                    return;
                }
                AfterExport::Report => {
                    crate::show_shot_status(&app, "Couldn't save the annotated shot");
                    return;
                }
                AfterExport::Close => ed.close(),
            }
            match (kind, done) {
                (Commit::Pin, Some(Exported::Saved(stored))) => {
                    sfx::play(Sound::Pin);
                    crate::open_floating_pin(&app, &stored.picture, false);
                }
                (Commit::Studio, Some(Exported::Saved(stored))) => {
                    crate::open_studio_project(Some(&stored.project_id));
                }
                (_, Some(Exported::Clipboard)) => {
                    sfx::play(Sound::Copy);
                    crate::show_shot_status(&app, "Annotated shot copied");
                }
                (Commit::SaveBeside, Some(Exported::Saved(_))) => {
                    crate::show_shot_status(&app, "Saved as a new screenshot");
                }
                (_, Some(Exported::Saved(_))) => {
                    crate::show_shot_status(&app, "Annotated shot saved");
                }
                (_, None) => {}
            }
        });
    }

    fn ocr(self: &Rc<Self>) {
        if self.exporting.get() {
            return;
        }
        let Some((img, snap)) = self.job() else {
            self.say(
                if self.unreadable.get() {
                    "Couldn't read this screenshot"
                } else {
                    "Still loading…"
                },
                Some(2400),
            );
            return;
        };
        let bridge = self.client.borrow().clone();
        let draft = self.source.draft;
        self.say("Reading text…", None);
        let weak = Rc::downgrade(self);
        let token = self.live.get();
        let busy = crate::BusyGuard::new();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || ocr(&img, &snap, draft, bridge)).await;
            drop(busy);
            let Some(ed) = weak.upgrade().filter(|ed| ed.alive(token)) else {
                return;
            };
            match result {
                Ok(Ok(OcrOutcome::Copied(n))) => {
                    sfx::play(Sound::Copy);
                    ed.say(&format!("Copied {n} characters"), Some(2400));
                }
                Ok(Ok(OcrOutcome::Empty)) => ed.say("No text found", Some(2400)),
                Ok(Ok(OcrOutcome::NeedsTesseract)) => ed.say(
                    "Reading text from an unsaved shot needs tesseract. Save it first",
                    Some(4000),
                ),
                Ok(Err(error)) => {
                    eprintln!("reaper-overlay: annotate OCR failed: {error:#}");
                    ed.say("Couldn't read text", Some(2400));
                }
                Err(_) => ed.say("Couldn't read text", Some(2400)),
            }
        });
    }

    fn open_text(&self, x: f64, y: f64) {
        self.editing.set(None);
        self.text_at.set(self.to_image(x, y));
        self.text_entry.buffer().set_text("");
        let line = text_px(self.size.get(), self.unit()) * 1.25 * self.fit().scale;
        self.text_pop.set_pointing_to(Some(&gdk::Rectangle::new(
            x as i32,
            (y - line * 0.5) as i32,
            1,
            (line as i32).max(1),
        )));
        self.text_pop.popup();
    }

    fn edit_text(&self, index: usize) {
        let Some(mark) = self.history.borrow().current().marks.get(index).cloned() else {
            return;
        };
        let Shape::Text { at, text, .. } = &mark.shape else {
            return;
        };
        self.grab.borrow_mut().take();
        self.preview.borrow_mut().take();
        self.select(Some(index));
        self.editing.set(Some(index));
        self.text_at.set(*at);
        let buffer = self.text_entry.buffer();
        buffer.set_text(text);
        buffer.select_range(&buffer.start_iter(), &buffer.end_iter());
        let f = self.fit();
        let b = mark.bounds(self.unit());
        let (x0, y0) = self.to_screen(&f, (b.x, b.y));
        let (x1, y1) = self.to_screen(&f, (b.x + b.w, b.y + b.h));
        self.text_pop.set_pointing_to(Some(&gdk::Rectangle::new(
            x0 as i32,
            y0 as i32,
            ((x1 - x0) as i32).max(1),
            ((y1 - y0) as i32).max(1),
        )));
        self.text_pop.popup();
    }

    fn entry_text(&self) -> String {
        let buffer = self.text_entry.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    fn text_mark(&self, text: String) -> Mark {
        Mark {
            shape: Shape::Text {
                at: self.text_at.get(),
                text,
                font: self.font.get(),
                pill: self.pill.get(),
            },
            color: self.color(),
            size: self.size.get(),
        }
    }

    fn preview_text(&self) {
        if !self.typing.get() {
            return;
        }
        let text = self.entry_text();
        match self.editing.get() {
            Some(i) => {
                let mark = self.history.borrow().current().marks.get(i).cloned();
                if let Some(mut mark) = mark {
                    if let Shape::Text { text: t, .. } = &mut mark.shape {
                        *t = text;
                    }
                    *self.preview.borrow_mut() = Some((i, mark));
                }
            }
            None => {
                *self.draft.borrow_mut() = (!text.trim().is_empty()).then(|| self.text_mark(text));
            }
        }
        self.canvas.queue_draw();
    }

    fn finish_text(&self) {
        self.typing.set(false);
        let editing = self.editing.take();
        let discard = self.discard_text.replace(false);
        let text = self.entry_text();
        if editing.is_some() {
            self.preview.borrow_mut().take();
        }
        self.draft.borrow_mut().take();
        match editing {
            _ if discard => self.sync(),
            Some(i) => self.edit(|h| h.retext(i, &text)),
            None if text.trim().is_empty() => self.sync(),
            None => {
                let mark = self.text_mark(text.trim().to_owned());
                self.edit(|h| {
                    h.push(mark);
                    true
                });
            }
        }
        self.say_hint();
        self.canvas.grab_focus();
    }

    fn stamp_step(&self, x: f64, y: f64) {
        let at = self.to_image(x, y);
        let n = self.history.borrow().current().next_step();
        let mark = Mark {
            shape: Shape::Step { at, n },
            color: self.color(),
            size: self.size.get(),
        };
        self.edit(|h| {
            h.push(mark);
            true
        });
    }

    fn cells(&self, img: &Image) -> Option<Rc<RedactionCells>> {
        if let Some(c) = self.cells.borrow().as_ref() {
            return Some(Rc::clone(c));
        }
        let made = Rc::new(RedactionCells::new(img).ok()?);
        *self.cells.borrow_mut() = Some(Rc::clone(&made));
        Some(made)
    }

    fn redacted_base(&self, img: &Image, blurs: &[(Area, Redact)]) -> Result<cairo::ImageSurface> {
        let mut base = self.base.borrow_mut();
        if let Some((key, surface)) = base.as_ref() {
            if key.as_slice() == blurs {
                return Ok(surface.clone());
            }
        }
        let cells = if blurs.iter().any(|(_, s)| *s != Redact::Solid) {
            self.cells(img)
        } else {
            None
        };
        let surface = img.redacted(blurs, cells.as_deref())?;
        *base = Some((blurs.to_vec(), surface.clone()));
        Ok(surface)
    }

    /// Paints only the visible part of the redacted image, rendered once per view at device
    /// resolution: nearest-neighbour from 100 % up so zoomed pixels stay crisp.
    fn paint_image(&self, img: &Image, f: &Fit, cr: &cairo::Context) -> Result<()> {
        let dev = self.device_scale();
        let (cw, ch) = self.canvas_size();
        let visible = Area {
            x: f.view.x + (0.0 - f.ox) / f.scale,
            y: f.view.y + (0.0 - f.oy) / f.scale,
            w: cw / f.scale,
            h: ch / f.scale,
        }
        .intersect(f.view);
        let Some([vx, vy, vw, vh]) = visible.pixels(img.width, img.height) else {
            return Ok(());
        };
        let visible = Area {
            x: f64::from(vx),
            y: f64::from(vy),
            w: f64::from(vw),
            h: f64::from(vh),
        }
        .intersect(f.view);
        let size = (
            ((visible.w * f.scale * dev).round() as i32).max(1),
            ((visible.h * f.scale * dev).round() as i32).max(1),
        );
        let ratio = f.scale * dev;
        let moving = self.moving.get();
        let key = ViewKey {
            blurs: self.base_redactions(),
            visible,
            size,
            smooth: !moving || ratio >= 0.999,
        };
        let mut cache = self.view_cache.borrow_mut();
        if cache.as_ref().is_none_or(|c| !c.key.serves(&key)) {
            let base = self.redacted_base(img, &key.blurs)?;
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size.0, size.1)?;
            {
                let c = cairo::Context::new(&surface)?;
                c.scale(f64::from(size.0) / visible.w, f64::from(size.1) / visible.h);
                c.set_source_surface(&base, -visible.x, -visible.y)?;
                c.source().set_filter(view_filter(ratio, moving));
                c.paint()?;
            }
            let at = (
                f.ox + (visible.x - f.view.x) * f.scale,
                f.oy + (visible.y - f.view.y) * f.scale,
            );
            *cache = Some(ViewCache { key, surface, at });
        }
        if let Some(c) = cache.as_mut() {
            c.at = (
                f.ox + (c.key.visible.x - f.view.x) * f.scale,
                f.oy + (c.key.visible.y - f.view.y) * f.scale,
            );
            let snap = |v: f64| (v * dev).round() / dev;
            cr.save()?;
            cr.translate(snap(c.at.0), snap(c.at.1));
            cr.scale(1.0 / dev, 1.0 / dev);
            cr.set_source_surface(&c.surface, 0.0, 0.0)?;
            cr.source().set_filter(cairo::Filter::Nearest);
            cr.paint()?;
            cr.restore()?;
        }
        Ok(())
    }

    fn base_redactions(&self) -> Vec<(Area, Redact)> {
        let moving = self.preview.borrow().as_ref().map(|(i, _)| *i);
        let nudging = self.nudging.get();
        let history = self.history.borrow();
        redactions_of(
            history
                .current()
                .marks
                .iter()
                .enumerate()
                .filter(|(i, _)| Some(*i) != moving && Some(*i) != nudging)
                .map(|(_, m)| m),
        )
    }

    fn draw_selection(
        &self,
        cr: &cairo::Context,
        f: &Fit,
        mark: &Mark,
        unit: f64,
        selected: bool,
    ) -> Result<()> {
        let b = mark.bounds(unit);
        let (x0, y0) = self.to_screen(f, (b.x, b.y));
        let (x1, y1) = self.to_screen(f, (b.x + b.w, b.y + b.h));
        let pad = 4.0;
        let c = self.theme().accent();
        cr.save()?;
        if !(selected && matches!(mark.shape, Shape::Arrow { .. })) {
            glass::rounded_rect(
                cr,
                x0.round() - pad + 0.5,
                y0.round() - pad + 0.5,
                (x1 - x0).round() + 2.0 * pad,
                (y1 - y0).round() + 2.0 * pad,
                6.0,
            );
            cr.set_source_rgba(1.0, 1.0, 1.0, if selected { 0.55 } else { 0.28 });
            cr.set_line_width(3.0);
            cr.stroke_preserve()?;
            cr.set_source_rgba(c.r, c.g, c.b, if selected { 1.0 } else { 0.55 });
            cr.set_line_width(1.5);
            cr.stroke()?;
        }
        if selected {
            for (_, p) in mark.handles() {
                let (x, y) = self.to_screen(f, p);
                cr.new_sub_path();
                cr.arc(x, y, 6.0, 0.0, TAU);
                cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                cr.fill_preserve()?;
                cr.set_source_rgba(c.r, c.g, c.b, 1.0);
                cr.set_line_width(1.5);
                cr.stroke()?;
            }
        }
        cr.restore()?;
        Ok(())
    }

    fn draw(&self, cr: &cairo::Context, cw: f64, ch: f64) -> Result<()> {
        let theme = self.theme();
        let expanded = self.is_expanded();
        let radius = well_radius(expanded);
        cr.save()?;
        glass::rounded_rect(cr, 0.0, 0.0, cw, ch, radius);
        well_fill(theme).set(cr);
        cr.fill_preserve()?;
        cr.clip();
        let img = self.image.borrow().clone();
        if let Some(img) = img {
            let f = self.fit();
            self.paint_image(&img, &f, cr)?;
            let unit = self.unit();
            let cells = if self.wants_cells() {
                self.cells(&img)
            } else {
                None
            };
            let redact = (unit_for(img.width, img.height), cells.as_deref());
            cr.save()?;
            cr.rectangle(f.ox, f.oy, f.view.w * f.scale, f.view.h * f.scale);
            cr.clip();
            cr.translate(f.ox, f.oy);
            cr.scale(f.scale, f.scale);
            cr.translate(-f.view.x, -f.view.y);
            {
                let history = self.history.borrow();
                let preview = self.preview.borrow();
                let nudging = self.nudging.get();
                for (i, mark) in history.current().marks.iter().enumerate() {
                    match preview.as_ref() {
                        Some((j, live)) if *j == i => {
                            draw_preview(cr, live, unit, f.scale, redact)?;
                        }
                        _ if nudging == Some(i) => draw_preview(cr, mark, unit, f.scale, redact)?,
                        _ => draw_mark(cr, mark, unit)?,
                    }
                }
            }
            if let Some(mark) = self.draft.borrow().as_ref() {
                draw_preview(cr, mark, unit, f.scale, redact)?;
            }
            cr.restore()?;
            let selected = self.selected.get();
            if let Some(mark) = self
                .hover
                .get()
                .filter(|h| Some(*h) != selected)
                .and_then(|i| self.shown(i))
            {
                self.draw_selection(cr, &f, &mark, unit, false)?;
            }
            if let Some(mark) = selected.and_then(|i| self.shown(i)) {
                self.draw_selection(cr, &f, &mark, unit, true)?;
            }
            if let Some(c) = self.pending_crop.get() {
                draw_crop_frame(cr, &f, c, (cw, ch))?;
            }
            if self.wants_loupe() {
                self.draw_loupe(cr, &img, &f, (cw, ch))?;
            }
        }
        cr.restore()?;
        well_line(theme).set(cr);
        cr.set_line_width(1.0);
        if expanded {
            cr.move_to(0.0, 0.5);
            cr.line_to(cw, 0.5);
            cr.move_to(0.0, ch - 0.5);
            cr.line_to(cw, ch - 0.5);
        } else {
            glass::rounded_rect(cr, 0.5, 0.5, cw - 1.0, ch - 1.0, radius);
        }
        cr.stroke()?;
        Ok(())
    }
}

/// The loupe's radius and its distance from the pointer, in screen pixels.
const LOUPE_RADIUS: f64 = 58.0;
const LOUPE_GAP: f64 = 22.0;
/// How much closer the loupe looks than the view does.
const LOUPE_ZOOM: f64 = 4.0;
/// Screen pixels per image pixel from which the loupe draws the pixel grid.
const LOUPE_GRID_FROM: f64 = 8.0;

/// A placed picture's pixels, scaled down so its longer side is at most `max_side`.
fn load_inserted(img: &Image, max_side: i32) -> Result<Image> {
    let long = img.width.max(img.height);
    if long <= max_side {
        return Ok(img.clone());
    }
    let k = f64::from(max_side) / f64::from(long);
    let (w, h) = (
        ((f64::from(img.width) * k).round() as i32).max(1),
        ((f64::from(img.height) * k).round() as i32).max(1),
    );
    let src = img.surface_from(img.data.clone())?;
    let out = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
    {
        let cr = cairo::Context::new(&out)?;
        cr.scale(k, k);
        cr.set_source_surface(&src, 0.0, 0.0)?;
        cr.source().set_filter(cairo::Filter::Good);
        cr.paint()?;
    }
    Image::from_surface(&out)
}

/// Where a new picture lands: centred in `view`, at its own size or half the view,
/// whichever is smaller, its shape kept.
pub fn placed_area(img: &Image, view: Area) -> Area {
    let (w, h) = (f64::from(img.width.max(1)), f64::from(img.height.max(1)));
    let k = (view.w * 0.5 / w).min(view.h * 0.5 / h).min(1.0);
    let (w, h) = (w * k, h * k);
    Area {
        x: view.x + (view.w - w) * 0.5,
        y: view.y + (view.h - h) * 0.5,
        w,
        h,
    }
}

/// A mark being drawn or moved. A redaction shows its real effect, painted from the cached
/// grids (no rebuild of the redacted base per frame), under a dashed edge.
fn draw_preview(
    cr: &cairo::Context,
    mark: &Mark,
    unit: f64,
    scale: f64,
    (redact_unit, cells): (f64, Option<&RedactionCells>),
) -> Result<(), cairo::Error> {
    let Shape::Redact { area: a, style } = mark.shape else {
        return draw_mark(cr, mark, unit);
    };
    draw_redaction(cr, a, style, cells, redact_unit)?;
    cr.save()?;
    cr.rectangle(a.x, a.y, a.w, a.h);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.85);
    cr.set_line_width(1.5 / scale);
    cr.set_dash(&[6.0 / scale, 4.0 / scale], 0.0);
    cr.stroke()?;
    cr.restore()
}

fn draw_crop_frame(cr: &cairo::Context, f: &Fit, c: Area, (cw, ch): (f64, f64)) -> Result<()> {
    let x = f.ox + (c.x - f.view.x) * f.scale;
    let y = f.oy + (c.y - f.view.y) * f.scale;
    let (w, h) = (c.w * f.scale, c.h * f.scale);
    cr.save()?;
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.rectangle(0.0, 0.0, cw, ch);
    cr.rectangle(x, y, w, h);
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.52);
    cr.fill()?;
    cr.rectangle(x.round() + 0.5, y.round() + 0.5, w.round(), h.round());
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    cr.set_line_width(1.0);
    cr.stroke()?;
    cr.set_line_width(3.0);
    cr.set_line_cap(cairo::LineCap::Round);
    let arm = 10.0_f64.min(w * 0.5).min(h * 0.5);
    for (px, py, sx, sy) in [
        (x, y, 1.0, 1.0),
        (x + w, y, -1.0, 1.0),
        (x, y + h, 1.0, -1.0),
        (x + w, y + h, -1.0, -1.0),
    ] {
        cr.move_to(px + sx * arm, py);
        cr.line_to(px, py);
        cr.line_to(px, py + sy * arm);
    }
    cr.stroke()?;
    cr.restore()?;
    Ok(())
}

/// Every key Quick Annotate answers to, in three short columns.
fn shortcut_sheet() -> GtkBox {
    let tools: Vec<(String, &str)> = Tool::ALL
        .into_iter()
        .map(|t| (t.key().to_ascii_uppercase().to_string(), t.name()))
        .collect();
    let style: Vec<(String, &str)> = [
        ("1–6", "Colour"),
        ("S  [ ]", "Stroke size"),
        ("Q", "Lock active tool"),
        ("G", "Frame"),
        ("⇧C", "Crop shape"),
        ("Z", "Magnifier"),
        ("⇧", "Snap · square"),
        ("F", "Expand"),
        ("+ −", "Zoom"),
        ("0", "Fit"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let edit: Vec<(String, &str)> = [
        ("↵", "Copy"),
        ("Ctrl S", "Save over"),
        ("Ctrl ⇧S", "Save as new"),
        ("Ctrl Z", "Undo"),
        ("Ctrl ⇧Z", "Redo"),
        ("Ctrl D", "Duplicate"),
        ("Alt Drag", "Clone mark"),
        ("Ctrl Drag", "Move any mark"),
        ("Alt ↑↓←→", "Resize mark"),
        ("Ctrl V", "Paste image"),
        ("Del", "Remove"),
        ("Tab", "Next mark"),
        ("Space", "Pan"),
        ("Esc", "Deselect / Close"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let sheet = GtkBox::new(Orientation::Horizontal, 28);
    sheet.add_css_class("qa-keys");
    for (heading, rows) in [("Tools", tools), ("Style", style), ("Edit", edit)] {
        let column = gtk4::Grid::new();
        column.set_row_spacing(5);
        column.set_column_spacing(10);
        let title = Label::new(Some(heading));
        title.add_css_class("qa-keys-title");
        title.set_halign(Align::Start);
        column.attach(&title, 0, 0, 2, 1);
        for (row, (key, name)) in rows.iter().enumerate() {
            let row = i32::try_from(row).unwrap_or(0) + 1;
            let cap = Label::new(Some(key));
            cap.add_css_class("qa-key");
            cap.set_halign(Align::End);
            let label = Label::new(Some(name));
            label.add_css_class("qa-keys-name");
            label.set_halign(Align::Start);
            column.attach(&cap, 0, row, 1, 1);
            column.attach(&label, 1, row, 1, 1);
        }
        sheet.append(&column);
    }
    sheet
}

fn chip(label: &str, tip: &str) -> Button {
    let btn = Button::with_label(label);
    btn.add_css_class("tray-chip");
    btn.add_css_class("qa-chip");
    btn.set_valign(Align::Center);
    btn.set_tooltip_text(Some(tip));
    btn
}

fn icon_chip(icon: Icon, label: &str, class: &str) -> Button {
    let row = GtkBox::new(Orientation::Horizontal, 6);
    row.append(IconView::new(icon).widget());
    row.append(&Label::new(Some(label)));
    let btn = Button::new();
    btn.set_child(Some(&row));
    btn.add_css_class(class);
    btn.set_valign(Align::Center);
    btn.update_property(&[A11y::Label(label)]);
    btn
}

fn swatch(index: usize, current: &Rc<Cell<usize>>) -> (Button, DrawingArea) {
    let swatch = &SPEC.colors[index];
    let (name, color) = (swatch.label.as_str(), swatch.value);
    let area = DrawingArea::new();
    area.set_content_width(22);
    area.set_content_height(22);
    area.set_can_target(false);
    let current = Rc::clone(current);
    area.set_draw_func(move |area, cr, w, h| {
        let (cx, cy) = (f64::from(w) * 0.5, f64::from(h) * 0.5);
        let ink = Rgba::from(area.color());
        cr.new_sub_path();
        cr.arc(cx, cy, 7.0, 0.0, TAU);
        color.set(cr);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(ink.r, ink.g, ink.b, 0.22);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        if current.get() == index {
            cr.new_sub_path();
            cr.arc(cx, cy, 10.0, 0.0, TAU);
            cr.set_source_rgba(ink.r, ink.g, ink.b, 0.92);
            cr.set_line_width(2.0);
            let _ = cr.stroke();
        }
    });
    let btn = Button::new();
    btn.set_child(Some(&area));
    btn.add_css_class("qa-swatch");
    btn.set_tooltip_text(Some(&format!("{name}  {}", index + 1)));
    btn.update_property(&[A11y::Label(name)]);
    (btn, area)
}

/// The smallest output: the first frame always fits whichever one Hyprland maps it on.
fn smallest_monitor() -> (i32, i32) {
    let Some(display) = gdk::Display::default() else {
        return (1920, 1080);
    };
    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i)?.downcast::<gdk::Monitor>().ok())
        .map(|m| {
            let g = m.geometry();
            (g.width(), g.height())
        })
        .filter(|(w, h)| *w > 0 && *h > 0)
        .min_by_key(|(w, h)| i64::from(*w) * i64::from(*h))
        .unwrap_or((1920, 1080))
}

/// Invisible strips along the window's edges and corners that start a compositor resize:
/// the window has no decorations, so it carries its own grab handles.
fn add_resize_handles(win: &ApplicationWindow, frame: &Overlay) {
    let edges = [
        (
            gdk::SurfaceEdge::North,
            Align::Fill,
            Align::Start,
            "n-resize",
        ),
        (gdk::SurfaceEdge::South, Align::Fill, Align::End, "s-resize"),
        (
            gdk::SurfaceEdge::West,
            Align::Start,
            Align::Fill,
            "w-resize",
        ),
        (gdk::SurfaceEdge::East, Align::End, Align::Fill, "e-resize"),
        (
            gdk::SurfaceEdge::NorthWest,
            Align::Start,
            Align::Start,
            "nw-resize",
        ),
        (
            gdk::SurfaceEdge::NorthEast,
            Align::End,
            Align::Start,
            "ne-resize",
        ),
        (
            gdk::SurfaceEdge::SouthWest,
            Align::Start,
            Align::End,
            "sw-resize",
        ),
        (
            gdk::SurfaceEdge::SouthEast,
            Align::End,
            Align::End,
            "se-resize",
        ),
    ];
    for (edge, halign, valign, cursor) in edges {
        let grip = GtkBox::new(Orientation::Horizontal, 0);
        grip.add_css_class("qa-resize");
        grip.set_halign(halign);
        grip.set_valign(valign);
        let corner = halign != Align::Fill && valign != Align::Fill;
        let thick = if corner { 24 } else { 10 };
        grip.set_size_request(
            if halign == Align::Fill { -1 } else { thick },
            if valign == Align::Fill { -1 } else { thick },
        );
        grip.set_cursor_from_name(Some(cursor));
        let press = GestureClick::new();
        press.set_button(gdk::BUTTON_PRIMARY);
        let weak = win.downgrade();
        let target = grip.downgrade();
        press.connect_pressed(move |gesture, _, x, y| {
            let (Some(win), Some(grip)) = (weak.upgrade(), target.upgrade()) else {
                return;
            };
            if win.is_maximized() {
                return;
            }
            let Some(toplevel) = win
                .surface()
                .and_then(|s| s.dynamic_cast::<gdk::Toplevel>().ok())
            else {
                return;
            };
            let Some(device) = gesture.device() else {
                return;
            };
            let at = grip
                .compute_point(&win, &gtk4::graphene::Point::new(x as f32, y as f32))
                .map_or((x, y), |p| (f64::from(p.x()), f64::from(p.y())));
            gesture.set_state(EventSequenceState::Claimed);
            toplevel.begin_resize(
                edge,
                Some(&device),
                gdk::BUTTON_PRIMARY as i32,
                at.0,
                at.1,
                gesture.current_event_time(),
            );
        });
        grip.add_controller(press);
        frame.add_overlay(&grip);
    }
}

const WINDOW_TITLE: &str = "Reaper Quick Annotate";

/// Floats the editor on Hyprland when no window rule did, so it opens as a centred card at
/// its own size rather than a tile. Retries briefly: the window reaches Hyprland's client
/// list a moment after GTK maps it.
/// The size to float at: the size the window last had, so a window shown again after a
/// failed export keeps the size the user dragged it to, or its default before the first
/// allocation.
fn float_size(current: (i32, i32), default: (i32, i32)) -> (i32, i32) {
    if current.0 > 0 && current.1 > 0 {
        current
    } else {
        default
    }
}

fn float_on_hyprland(size: (i32, i32)) {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return;
    }
    glib::spawn_future_local(async move {
        for _ in 0..6 {
            let found = gio::spawn_blocking(move || hypr::float_own_window(WINDOW_TITLE, size))
                .await
                .ok()
                .flatten();
            if found.is_some() {
                return;
            }
            glib::timeout_future(Duration::from_millis(60)).await;
        }
    });
}

/// Opens Quick-Annotate on `source` in its own floating window: a real toplevel, so
/// Super+Q closes it, its edges resize it and it maximizes like any app. The window shows at
/// once; the pixels decode behind it. Edited drafts require confirmation before closing.
pub fn open(app: &Application, client: &Rc<RefCell<BridgeClient>>, source: Source) {
    open_with_image(app, client, source, false, None);
}

pub fn open_with_preloaded(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    source: Source,
    preloaded: Option<Arc<Image>>,
) {
    open_with_image(app, client, source, false, preloaded);
}

pub fn open_from_corner(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    source: Source,
    from_corner: bool,
) {
    open_with_image(app, client, source, from_corner, None);
}

fn open_with_image(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    mut source: Source,
    from_corner: bool,
    preloaded: Option<Arc<Image>>,
) {
    if gdk::Display::default().is_none() {
        discard_draft(&source, &runtime_dir());
        crate::open_studio_window();
        return;
    }
    let project = source.media.as_ref().and_then(|media| {
        let id = source.project_id.as_deref()?;
        match load_project(&reaper_core::project::projects_dir(), id).ok()? {
            ReaperProject::Screenshot(project) if Path::new(&project.image_path) == media => {
                Some(project)
            }
            _ => None,
        }
    });
    if let Some(media) = source.media.as_ref().filter(|_| project.is_some()) {
        source.path = media.clone();
    }
    let dims = preloaded
        .as_ref()
        .map(|img| (img.width, img.height))
        .filter(|(w, h)| *w > 0 && *h > 0)
        .or_else(|| {
            Pixbuf::file_info(&source.path)
                .map(|(_, w, h)| (w, h))
                .filter(|(w, h)| *w > 0 && *h > 0)
        });
    let Some(dims) = dims else {
        discard_draft(&source, &runtime_dir());
        crate::show_shot_status(app, "Couldn't open that screenshot");
        return;
    };

    let mut initial = Snapshot::default();
    if let Some(project) = &project {
        let marks = project
            .annotations
            .iter()
            .map(|item| load_mark(item, dims))
            .collect::<Option<Vec<_>>>();
        match (project.crop.as_ref(), marks) {
            (None, Some(marks)) => initial.marks = marks,
            _ => {
                crate::open_studio_project(Some(&project.id));
                return;
            }
        }
    }

    let (cw, ch) = canvas_size(dims, smallest_monitor());
    let win = ApplicationWindow::builder()
        .application(app)
        .title(WINDOW_TITLE)
        .decorated(false)
        .resizable(true)
        .default_width(cw + 2 * PAD as i32)
        .default_height(ch + (2.0 * PAD + TOPBAR_H + TOOLBAR_H + 12.0) as i32)
        .build();
    win.add_css_class("reaper-window");
    win.add_css_class("reaper-annotate-window");
    crate::current_theme().apply_class(&win);
    win.set_size_request(MIN_W as i32, MIN_H as i32);

    let body = GtkBox::new(Orientation::Vertical, 8);
    body.add_css_class("qa-body");

    let top = GtkBox::new(Orientation::Horizontal, 4);
    top.add_css_class("qa-topbar");
    let cancel_btn = Button::new();
    cancel_btn.set_child(Some(IconView::new(Icon::Close).widget()));
    cancel_btn.add_css_class("qa-cancel");
    cancel_btn.set_valign(Align::Center);
    cancel_btn.update_property(&[A11y::Label("Cancel")]);
    crate::attach_custom_tooltip(&cancel_btn, "Cancel", "Esc · Super+Q");
    top.append(&cancel_btn);
    let titles = GtkBox::new(Orientation::Horizontal, 8);
    titles.set_valign(Align::Center);
    let title = Label::new(Some("Quick Annotate"));
    title.add_css_class("qa-title");
    let dims_label = Label::new(None);
    dims_label.add_css_class("qa-dims");
    titles.append(&title);
    titles.append(&dims_label);
    top.append(&titles);
    let spacer = GtkBox::new(Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    top.append(&spacer);

    let zoom_group = GtkBox::new(Orientation::Horizontal, 0);
    zoom_group.add_css_class("qa-zoom");
    zoom_group.set_valign(Align::Center);
    let zoom_out = Button::with_label("−");
    let zoom_label = Label::new(Some("Fit"));
    zoom_label.add_css_class("qa-zoom-label");
    let zoom_reset = Button::new();
    zoom_reset.set_child(Some(&zoom_label));
    let zoom_in = Button::with_label("+");
    let zoom_fit = Button::with_label("Fit");
    for (b, t, d) in [
        (&zoom_out, "Zoom out", "−  ·  Ctrl+scroll"),
        (&zoom_reset, "Actual pixels", "Ctrl+1 · click again to fit"),
        (&zoom_in, "Zoom in", "+  ·  Ctrl+scroll"),
        (&zoom_fit, "Fit", "0 · Space+drag or middle-drag pans"),
    ] {
        b.add_css_class("qa-zoom-btn");
        crate::attach_custom_tooltip(b, t, d);
        zoom_group.append(b);
    }
    top.append(&zoom_group);
    top.append(&crate::divider());
    let (expand_btn, expand_view) =
        crate::pill_button(Icon::Maximize, "Expand", "F · double-click the title bar");
    expand_btn.add_css_class("qa-expand");
    top.append(&expand_btn);
    let frame_btn = chip(
        "Frame",
        "G · Add a studio gradient backdrop, rounded corners and a shadow on export",
    );
    let ocr_btn = chip(
        "Copy text",
        "Copy the text in this shot (redactions stay redacted)",
    );
    let pin_btn = chip("Pin", "Save and float it above every window");
    let studio_btn = chip("Studio", "Save, then backdrops and frames in Reaper Studio");
    for b in [&frame_btn, &ocr_btn, &pin_btn, &studio_btn] {
        top.append(b);
    }
    let save_btn = icon_chip(Icon::Save, "Save", "qa-save");
    crate::attach_custom_tooltip(
        &save_btn,
        "Save",
        "Ctrl+S over the shot · Ctrl+Shift+S as a new one",
    );
    let copy_btn = icon_chip(Icon::Copy, "Copy", "qa-copy");
    crate::attach_custom_tooltip(&copy_btn, "Copy", "Enter · Ctrl+C · full resolution");
    top.append(&save_btn);
    top.append(&copy_btn);
    let handle = WindowHandle::new();
    handle.set_child(Some(&top));
    body.append(&handle);

    let canvas = DrawingArea::new();
    canvas.add_css_class("qa-canvas");
    canvas.set_hexpand(true);
    canvas.set_vexpand(true);
    canvas.set_content_width(cw.min(320));
    canvas.set_content_height(ch.min(200));
    canvas.set_focusable(true);
    let status = Label::new(None);
    status.add_css_class("qa-status");
    status.set_wrap(true);
    status.set_wrap_mode(pango::WrapMode::WordChar);
    status.set_justify(gtk4::Justification::Center);
    status.set_max_width_chars(64);
    let status_pill = Revealer::builder()
        .transition_type(RevealerTransitionType::Crossfade)
        .transition_duration(160)
        .child(&status)
        .reveal_child(false)
        .halign(Align::Center)
        .valign(Align::End)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .can_target(false)
        .build();
    let well = Overlay::new();
    well.set_child(Some(&canvas));
    well.add_overlay(&status_pill);
    let keys_sheet = Revealer::builder()
        .transition_type(RevealerTransitionType::Crossfade)
        .transition_duration(160)
        .child(&shortcut_sheet())
        .reveal_child(false)
        .halign(Align::Center)
        .valign(Align::Center)
        .can_target(false)
        .build();
    well.add_overlay(&keys_sheet);
    body.append(&well);

    let bar = GtkBox::new(Orientation::Horizontal, 2);
    bar.add_css_class("qa-toolbar");
    let (lock_btn, lock_view) = crate::pill_button(
        Icon::Lock,
        "Keep tool active  Q",
        "On: keep drawing the same tool · Off: switch back to Select after each shape",
    );
    lock_btn.add_css_class("qa-tool");
    lock_btn.set_focus_on_click(false);
    bar.append(&lock_btn);
    bar.append(&crate::divider());
    let mut tools = Vec::new();
    for tool in Tool::ALL {
        let (btn, _) = crate::pill_button(tool.icon(), tool.title(), tool.hint());
        btn.add_css_class("qa-tool");
        btn.set_focus_on_click(false);
        bar.append(&btn);
        tools.push((tool, btn));
    }
    bar.append(&crate::divider());
    let color = Rc::new(Cell::new(0));
    let mut swatch_buttons = Vec::new();
    let mut swatches = Vec::new();
    for index in 0..SWATCHES.len() {
        let (btn, area) = swatch(index, &color);
        bar.append(&btn);
        swatch_buttons.push(btn);
        swatches.push(area);
    }
    let size_label = Label::new(Some(Size::default().label()));
    let size_btn = Button::new();
    size_btn.set_child(Some(&size_label));
    size_btn.add_css_class("pill-btn");
    size_btn.add_css_class("qa-size");
    crate::attach_custom_tooltip(&size_btn, "Stroke size", "S · Small · Medium · Large");
    bar.append(&size_btn);
    let font_box = GtkBox::new(Orientation::Horizontal, 3);
    font_box.add_css_class("qa-fonts");
    font_box.set_valign(Align::Center);
    let mut fonts = Vec::new();
    for font in TextFont::ALL {
        let btn = Button::with_label(font.label());
        btn.add_css_class("qa-font");
        btn.add_css_class(font.css());
        btn.set_tooltip_text(Some(font.family().as_str()));
        font_box.append(&btn);
        fonts.push((font, btn));
    }
    let text_box = GtkBox::new(Orientation::Horizontal, 2);
    text_box.set_valign(Align::Center);
    text_box.append(&font_box);
    let (pill_btn, _) = crate::pill_button(
        Icon::TextPill,
        "Text backdrop",
        "A pill behind the label keeps it readable on any shot",
    );
    pill_btn.add_css_class("qa-tool");
    text_box.append(&pill_btn);
    let font_row = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideRight)
        .transition_duration(160)
        .child(&text_box)
        .reveal_child(false)
        .build();
    bar.append(&font_row);
    let redact_box = GtkBox::new(Orientation::Horizontal, 3);
    redact_box.add_css_class("qa-fonts");
    redact_box.set_valign(Align::Center);
    let mut redacts = Vec::new();
    for style in Redact::ALL {
        let btn = Button::with_label(style.label());
        btn.add_css_class("qa-font");
        btn.set_tooltip_text(Some(style.tip()));
        redact_box.append(&btn);
        redacts.push((style, btn));
    }
    let redact_row = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideRight)
        .transition_duration(160)
        .child(&redact_box)
        .reveal_child(false)
        .build();
    bar.append(&redact_row);
    let aspect_box = GtkBox::new(Orientation::Horizontal, 3);
    aspect_box.add_css_class("qa-fonts");
    aspect_box.set_valign(Align::Center);
    let mut aspects = Vec::new();
    for aspect in CropAspect::ALL {
        let btn = Button::with_label(aspect.label());
        btn.add_css_class("qa-font");
        btn.set_tooltip_text(Some("Crop shape · Shift+C cycles"));
        aspect_box.append(&btn);
        aspects.push((aspect, btn));
    }
    let aspect_row = Revealer::builder()
        .transition_type(RevealerTransitionType::SlideRight)
        .transition_duration(160)
        .child(&aspect_box)
        .reveal_child(false)
        .build();
    bar.append(&aspect_row);
    bar.append(&crate::divider());
    let (undo_btn, _) = crate::pill_button(Icon::Undo, "Undo", "Ctrl+Z");
    let (redo_btn, _) = crate::pill_button(Icon::Redo, "Redo", "Ctrl+Shift+Z · Ctrl+Y");
    bar.append(&undo_btn);
    bar.append(&redo_btn);
    let keys_btn = Button::with_label("?");
    keys_btn.add_css_class("pill-btn");
    keys_btn.add_css_class("qa-size");
    keys_btn.update_property(&[A11y::Label("Keyboard shortcuts")]);
    crate::attach_custom_tooltip(&keys_btn, "Keyboard shortcuts", "?");
    bar.append(&keys_btn);
    let bar_end = GtkBox::new(Orientation::Horizontal, 0);
    bar_end.set_hexpand(true);
    bar.append(&bar_end);
    let apply_btn = chip("Apply crop", "Enter");
    apply_btn.add_css_class("is-accent");
    apply_btn.set_visible(false);
    bar.append(&apply_btn);
    body.append(&bar);

    let entry = TextView::new();
    entry.set_wrap_mode(WrapMode::None);
    entry.set_accepts_tab(false);
    entry.set_size_request(240, -1);
    entry.update_property(&[A11y::Label("Label text")]);
    let text_pop = Popover::builder()
        .child(&entry)
        .position(PositionType::Bottom)
        .has_arrow(false)
        .build();
    text_pop.add_css_class("pill-popover");
    text_pop.add_css_class("qa-text-pop");
    text_pop.set_parent(&canvas);
    {
        let pop = text_pop.clone();
        canvas.connect_destroy(move |_| pop.unparent());
    }

    let token = next_token();
    let ed = Rc::new(Editor {
        app: app.clone(),
        client: Rc::clone(client),
        project,
        initial: initial.clone(),
        source,
        win: win.clone(),
        canvas: canvas.clone(),
        dims: Cell::new(dims),
        image: RefCell::new(None),
        history: RefCell::new(History {
            now: initial,
            ..History::default()
        }),
        tool: Cell::new(Tool::Arrow),
        tool_locked: Cell::new(true),
        color: Rc::clone(&color),
        size: Cell::new(Size::default()),
        font: Cell::new(TextFont::default()),
        pill: Cell::new(true),
        redact: Cell::new(Redact::default()),
        draft: RefCell::new(None),
        selected: Cell::new(None),
        hover: Cell::new(None),
        grab: RefCell::new(None),
        preview: RefCell::new(None),
        editing: Cell::new(None),
        discard_text: Cell::new(false),
        discard_prompt: Cell::new(None),
        close_after_action: Cell::new(false),
        cursor: Cell::new(""),
        drag_from: Cell::new(None),
        pending_crop: Cell::new(None),
        typing: Cell::new(false),
        text_at: Cell::new((0.0, 0.0)),
        zoom: Cell::new(None),
        pan: Cell::new((0.0, 0.0)),
        pan_from: Cell::new(None),
        space_down: Cell::new(false),
        pointer: Cell::new((0.0, 0.0)),
        base: RefCell::new(None),
        cells: RefCell::new(None),
        view_cache: RefCell::new(None),
        moving: Rc::new(Cell::new(false)),
        settle_gen: Rc::new(Cell::new(0)),
        status,
        status_pill,
        last_hint: Cell::new(""),
        dims_label,
        zoom_label,
        status_gen: Rc::new(Cell::new(0)),
        tools,
        lock_btn: lock_btn.clone(),
        lock_view,
        swatches,
        fonts,
        font_row,
        pill_btn: pill_btn.clone(),
        redacts,
        redact_row,
        size_label,
        undo_btn: undo_btn.clone(),
        redo_btn: redo_btn.clone(),
        apply_btn: apply_btn.clone(),
        expand_view,
        expanded: Cell::new(false),
        text_pop: text_pop.clone(),
        text_entry: entry.clone(),
        live: Cell::new(token),
        queued: Cell::new(None),
        unreadable: Cell::new(false),
        exporting: Cell::new(false),
        framed: Cell::new(false),
        frame_btn: frame_btn.clone(),
        crop_aspect: Cell::new(CropAspect::default()),
        aspects,
        aspect_row,
        loupe: Cell::new(false),
        brush: Cell::new(None),
        keys_sheet,
        nudging: Cell::new(None),
        nudge_gen: Cell::new(0),
    });

    let with = |f: fn(&Rc<Editor>)| {
        let weak = Rc::downgrade(&ed);
        move |_: &Button| {
            if let Some(ed) = weak.upgrade() {
                f(&ed);
            }
        }
    };
    cancel_btn.connect_clicked(with(|ed| ed.win.close()));
    copy_btn.connect_clicked(with(|ed| ed.finish(Commit::Copy)));
    save_btn.connect_clicked(with(|ed| ed.finish(Commit::Save)));
    pin_btn.connect_clicked(with(|ed| ed.finish(Commit::Pin)));
    studio_btn.connect_clicked(with(|ed| ed.finish(Commit::Studio)));
    ocr_btn.connect_clicked(with(|ed| ed.ocr()));
    frame_btn.connect_clicked(with(|ed| ed.toggle_frame()));
    apply_btn.connect_clicked(with(|ed| ed.apply_crop()));
    lock_btn.connect_clicked(with(|ed| ed.toggle_tool_lock()));
    expand_btn.connect_clicked(with(|ed| ed.toggle_maximized()));
    undo_btn.connect_clicked(with(|ed| ed.step_history(false)));
    redo_btn.connect_clicked(with(|ed| ed.step_history(true)));
    pill_btn.connect_clicked(with(|ed| ed.apply(Restyle::Pill(!ed.pill.get()))));
    zoom_in.connect_clicked(with(|ed| ed.zoom_by(true, None)));
    zoom_out.connect_clicked(with(|ed| ed.zoom_by(false, None)));
    zoom_fit.connect_clicked(with(|ed| ed.set_zoom(None, None)));
    zoom_reset.connect_clicked(with(|ed| {
        let actual = ed.zoom.get().is_some_and(|z| (z - 1.0).abs() < 1e-3);
        ed.set_zoom(if actual { None } else { Some(1.0) }, None);
    }));
    size_btn.connect_clicked(with(|ed| ed.apply(Restyle::Size(ed.size.get().next()))));
    keys_btn.connect_clicked(with(|ed| ed.toggle_keys()));

    {
        let weak = Rc::downgrade(&ed);
        canvas.set_draw_func(move |_, cr, w, h| {
            if let Some(ed) = weak.upgrade() {
                if let Err(error) = ed.draw(cr, f64::from(w), f64::from(h)) {
                    eprintln!("reaper-overlay: annotate draw failed: {error:#}");
                }
            }
        });
        let weak = Rc::downgrade(&ed);
        canvas.connect_resize(move |_, _, _| {
            if let Some(ed) = weak.upgrade() {
                ed.mark_moving();
                ed.sync_zoom();
            }
        });
    }
    for (tool, btn) in &ed.tools {
        let weak = Rc::downgrade(&ed);
        let tool = *tool;
        btn.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.set_tool(tool);
            }
        });
    }
    for (font, btn) in &ed.fonts {
        let weak = Rc::downgrade(&ed);
        let font = *font;
        btn.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.apply(Restyle::Font(font));
            }
        });
    }
    for (aspect, btn) in &ed.aspects {
        let weak = Rc::downgrade(&ed);
        let aspect = *aspect;
        btn.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.set_aspect(aspect);
            }
        });
    }
    for (style, btn) in &ed.redacts {
        let weak = Rc::downgrade(&ed);
        let style = *style;
        btn.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.apply(Restyle::Redact(style));
            }
        });
    }
    for (index, btn) in swatch_buttons.iter().enumerate() {
        let weak = Rc::downgrade(&ed);
        btn.connect_clicked(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.apply(Restyle::Color(SWATCHES[index].1));
            }
        });
    }
    {
        let text_keys = EventControllerKey::new();
        let weak = Rc::downgrade(&ed);
        text_keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(ed) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter
                    if !mods.contains(gdk::ModifierType::SHIFT_MASK) =>
                {
                    ed.text_pop.popdown();
                    glib::Propagation::Stop
                }
                gdk::Key::Escape => {
                    ed.discard_text.set(true);
                    ed.text_pop.popdown();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        entry.add_controller(text_keys);
        let weak = Rc::downgrade(&ed);
        entry.buffer().connect_changed(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.preview_text();
            }
        });
        let weak = Rc::downgrade(&ed);
        text_pop.connect_show(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.typing.set(true);
                ed.text_entry.grab_focus();
            }
        });
        let weak = Rc::downgrade(&ed);
        text_pop.connect_closed(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.finish_text();
            }
        });
    }

    let motion = EventControllerMotion::new();
    {
        let weak = Rc::downgrade(&ed);
        motion.connect_motion(move |_, x, y| {
            if let Some(ed) = weak.upgrade() {
                ed.pointer.set((x, y));
                ed.hover_at(x, y);
                if ed.loupe.get() {
                    ed.canvas.queue_draw();
                }
            }
        });
        let weak = Rc::downgrade(&ed);
        motion.connect_leave(move |_| {
            if let Some(ed) = weak.upgrade() {
                if ed.hover.take().is_some() {
                    ed.canvas.queue_draw();
                }
            }
        });
    }
    canvas.add_controller(motion);

    let drag = GestureDrag::new();
    drag.set_button(gdk::BUTTON_PRIMARY);
    {
        let weak = Rc::downgrade(&ed);
        drag.connect_drag_begin(move |gesture, x, y| {
            let Some(ed) = weak.upgrade() else {
                return;
            };
            if ed.image.borrow().is_none() {
                return;
            }
            if ed.space_down.get() {
                ed.pan_from.set(Some(ed.pan.get()));
                ed.canvas.set_cursor_from_name(Some("grabbing"));
                return;
            }
            let mods = gesture.current_event_state();
            let force_select = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let clone_drag = mods.contains(gdk::ModifierType::ALT_MASK);
            let p = ed.to_image(x, y);
            ed.drag_from.set(None);
            if ed.begin_grab(p, force_select, clone_drag) {
                ed.canvas.queue_draw();
                return;
            }
            match ed.tool.get() {
                t if t.is_click() || t == Tool::Select => {}
                Tool::Crop => {
                    ed.drag_from.set(Some(p));
                    ed.pending_crop.set(Some(Area::between(p, p)));
                }
                tool => {
                    ed.drag_from.set(Some(p));
                    ed.brush.set(Some(p));
                    *ed.draft.borrow_mut() =
                        Shape::dragged(tool, p, p, ed.redact.get()).map(|shape| Mark {
                            shape,
                            color: ed.color(),
                            size: ed.size.get(),
                        });
                }
            }
            ed.canvas.queue_draw();
        });
    }
    {
        let weak = Rc::downgrade(&ed);
        drag.connect_drag_update(move |gesture, dx, dy| {
            let (Some(ed), Some((sx, sy))) = (weak.upgrade(), gesture.start_point()) else {
                return;
            };
            if let Some((px, py)) = ed.pan_from.get() {
                ed.pan.set((px, py));
                ed.pan_by(dx, dy);
                return;
            }
            let shift = gesture
                .current_event_state()
                .contains(gdk::ModifierType::SHIFT_MASK);
            let raw = ed.to_image(sx + dx, sy + dy);
            ed.pointer.set((sx + dx, sy + dy));
            let moved = ed.grab.borrow().as_ref().map(|grab| {
                let mut mark = grab.original.clone();
                match grab.handle {
                    Some(handle) => mark.shape = mark.shape.reshaped(handle, raw, shift),
                    None => {
                        let (mx, my) = match (shift, dx.abs() > dy.abs()) {
                            (true, true) => (dx, 0.0),
                            (true, false) => (0.0, dy),
                            (false, _) => (dx, dy),
                        };
                        let scale = ed.fit().scale;
                        mark.shape.translate(mx / scale, my / scale);
                    }
                }
                (grab.index, mark)
            });
            if let Some(moved) = moved {
                *ed.preview.borrow_mut() = Some(moved);
                ed.canvas.queue_draw();
                return;
            }
            let Some(a) = ed.drag_from.get() else {
                return;
            };
            let tool = ed.tool.get();
            let b = if shift { constrain(tool, a, raw) } else { raw };
            if tool == Tool::Crop {
                ed.pending_crop.set(Some(ed.crop_drag(a, raw)));
                ed.apply_btn.set_visible(true);
            } else if let Some(mark) = ed.draft.borrow_mut().as_mut() {
                if let Shape::Pen(points) | Shape::Marker(points) = &mut mark.shape {
                    let scale = ed.fit().scale;
                    let brush = lazy_follow(ed.brush.get().unwrap_or(a), raw, LAZY_RADIUS / scale);
                    ed.brush.set(Some(brush));
                    if points
                        .last()
                        .is_none_or(|l| (l.0 - brush.0).hypot(l.1 - brush.1) >= 1.5 / scale)
                    {
                        points.push(brush);
                    }
                } else if let Some(shape) = Shape::dragged(tool, a, b, ed.redact.get()) {
                    mark.shape = shape;
                }
            }
            ed.canvas.queue_draw();
        });
    }
    {
        let weak = Rc::downgrade(&ed);
        drag.connect_drag_end(move |gesture, dx, dy| {
            let Some(ed) = weak.upgrade() else {
                return;
            };
            if ed.pan_from.take().is_some() {
                ed.sync();
                return;
            }
            let grab = ed.grab.borrow_mut().take();
            if let Some(grab) = grab {
                let moved = ed.preview.borrow_mut().take();
                match moved.filter(|(_, m)| *m != grab.original) {
                    Some((i, mark)) => ed.edit(|h| h.replace(i, mark)),
                    None if ed.tool.get() == Tool::Text && dx.hypot(dy) < 4.0 => {
                        ed.edit_text(grab.index);
                    }
                    None => ed.sync(),
                }
                return;
            }
            ed.drag_from.set(None);
            let tool = ed.tool.get();
            if tool.is_click() {
                let quiet = !ed.typing.get() && ed.editing.get().is_none();
                if let Some((sx, sy)) = gesture.start_point().filter(|_| dx.hypot(dy) < 4.0) {
                    if quiet && ed.image.borrow().is_some() {
                        if tool == Tool::Text {
                            ed.open_text(sx, sy);
                        } else {
                            ed.stamp_step(sx, sy);
                        }
                    }
                }
                return;
            }
            let min = 3.0 / ed.fit().scale;
            if let Some(c) = ed.pending_crop.get() {
                if c.w < min || c.h < min {
                    ed.pending_crop.set(None);
                }
            }
            let mut draft = ed.draft.borrow_mut().take();
            ed.brush.set(None);
            if let Some(Shape::Pen(points) | Shape::Marker(points)) =
                draft.as_mut().map(|mark| &mut mark.shape)
            {
                if let Some((sx, sy)) = gesture.start_point() {
                    let end = ed.to_image(sx + dx, sy + dy);
                    if points.last() != Some(&end) && points.len() > 1 {
                        points.push(end);
                    }
                }
                *points = smooth_stroke(points, STROKE_TOLERANCE / ed.fit().scale);
            }
            match draft {
                Some(mark) if mark.shape.is_meaningful(min) => {
                    let mut created = 0;
                    ed.edit(|h| {
                        h.push(mark);
                        created = h.current().marks.len().saturating_sub(1);
                        true
                    });
                    if tool.auto_selects() {
                        if !ed.tool_locked.get() {
                            ed.tool.set(Tool::Select);
                        }
                        ed.select(Some(created));
                    }
                }
                _ => ed.sync(),
            }
        });
    }
    canvas.add_controller(drag);

    let twice = GestureClick::new();
    twice.set_button(gdk::BUTTON_PRIMARY);
    {
        let weak = Rc::downgrade(&ed);
        twice.connect_pressed(move |_, presses, x, y| {
            let Some(ed) = weak.upgrade() else {
                return;
            };
            if presses != 2 || !matches!(ed.tool.get(), Tool::Select | Tool::Text) {
                return;
            }
            let p = ed.to_image(x, y);
            let label = hit_test_by(
                &ed.history.borrow().current().marks,
                p,
                ed.unit(),
                ed.tolerance(),
                |m| matches!(m.shape, Shape::Text { .. }),
            );
            if let Some(i) = label {
                ed.edit_text(i);
            }
        });
    }
    canvas.add_controller(twice);

    let middle = GestureDrag::new();
    middle.set_button(gdk::BUTTON_MIDDLE);
    {
        let weak = Rc::downgrade(&ed);
        middle.connect_drag_begin(move |_, _, _| {
            if let Some(ed) = weak.upgrade() {
                ed.pan_from.set(Some(ed.pan.get()));
                ed.canvas.set_cursor_from_name(Some("grabbing"));
            }
        });
        let weak = Rc::downgrade(&ed);
        middle.connect_drag_update(move |_, dx, dy| {
            if let Some(ed) = weak.upgrade() {
                if let Some(start) = ed.pan_from.get() {
                    ed.pan.set(start);
                    ed.pan_by(dx, dy);
                }
            }
        });
        let weak = Rc::downgrade(&ed);
        middle.connect_drag_end(move |_, _, _| {
            if let Some(ed) = weak.upgrade() {
                ed.pan_from.set(None);
                ed.sync();
            }
        });
    }
    canvas.add_controller(middle);

    let scroll = EventControllerScroll::new(EventControllerScrollFlags::BOTH_AXES);
    {
        let weak = Rc::downgrade(&ed);
        scroll.connect_scroll(move |ctrl, dx, dy| {
            let Some(ed) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let ctrl_held = ctrl
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK);
            if ctrl_held {
                if dy.abs() > f64::EPSILON {
                    ed.zoom_smoothly(dy, ctrl.unit() == gdk::ScrollUnit::Wheel);
                }
                return glib::Propagation::Stop;
            }
            if ed.zoom.get().is_none() {
                return glib::Propagation::Proceed;
            }
            let step = if ctrl.unit() == gdk::ScrollUnit::Wheel {
                40.0
            } else {
                1.0
            };
            ed.pan_by(-dx * step, -dy * step);
            glib::Propagation::Stop
        });
    }
    canvas.add_controller(scroll);

    let keys = EventControllerKey::new();
    keys.set_propagation_phase(PropagationPhase::Capture);
    {
        let weak = Rc::downgrade(&ed);
        keys.connect_key_released(move |_, key, _, _| {
            if key == gdk::Key::space {
                if let Some(ed) = weak.upgrade() {
                    ed.space_down.set(false);
                    ed.sync();
                }
            }
        });
    }
    {
        let weak = Rc::downgrade(&ed);
        keys.connect_key_pressed(move |_, key, keycode, mods| {
            let Some(ed) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if ed.typing.get() {
                return glib::Propagation::Proceed;
            }
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let alt = mods.contains(gdk::ModifierType::ALT_MASK);
            match key {
                gdk::Key::Escape if ed.keys_sheet.reveals_child() => {
                    ed.toggle_keys();
                    return glib::Propagation::Stop;
                }
                gdk::Key::question => {
                    ed.toggle_keys();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Escape => {
                    if ed.pending_crop.take().is_some() {
                        ed.sync();
                    } else if ed.selected.get().is_some() {
                        ed.select(None);
                    } else {
                        ed.win.close();
                    }
                    return glib::Propagation::Stop;
                }
                gdk::Key::Delete | gdk::Key::KP_Delete | gdk::Key::BackSpace
                    if ed.selected.get().is_some() =>
                {
                    ed.delete_selected();
                    return glib::Propagation::Stop;
                }
                gdk::Key::Left
                | gdk::Key::Right
                | gdk::Key::Up
                | gdk::Key::Down
                | gdk::Key::KP_Left
                | gdk::Key::KP_Right
                | gdk::Key::KP_Up
                | gdk::Key::KP_Down
                    if ed.selected.get().is_some() =>
                {
                    let d = if shift { 10.0 } else { 2.0 };
                    let (dx, dy) = match key {
                        gdk::Key::Left | gdk::Key::KP_Left => (-d, 0.0),
                        gdk::Key::Right | gdk::Key::KP_Right => (d, 0.0),
                        gdk::Key::Up | gdk::Key::KP_Up => (0.0, -d),
                        _ => (0.0, d),
                    };
                    if alt {
                        let Some(index) = ed.selected.get() else {
                            return glib::Propagation::Proceed;
                        };
                        if let Some(mut mark) = ed.shown(index) {
                            if let Some((handle, at)) = mark.handles().last().copied() {
                                let scale = ed.fit().scale;
                                mark.shape = mark.shape.reshaped(
                                    handle,
                                    (at.0 + dx / scale, at.1 + dy / scale),
                                    false,
                                );
                                ed.edit(|history| history.replace(index, mark));
                            }
                        }
                    } else {
                        ed.nudge(dx, dy);
                    }
                    return glib::Propagation::Stop;
                }
                gdk::Key::F2 => {
                    if let Some(index) = ed.selected.get() {
                        ed.edit_text(index);
                    }
                    return glib::Propagation::Stop;
                }
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab if ed.canvas.has_focus() => {
                    let pointer = ed.pointer.get();
                    let point = ed.to_image(pointer.0, pointer.1);
                    let hits: Vec<usize> = {
                        let history = ed.history.borrow();
                        history
                            .current()
                            .marks
                            .iter()
                            .enumerate()
                            .rev()
                            .filter_map(|(index, mark)| {
                                hit_test_by(
                                    std::slice::from_ref(mark),
                                    point,
                                    ed.unit(),
                                    ed.tolerance(),
                                    |_| true,
                                )
                                .map(|_| index)
                            })
                            .collect()
                    };
                    if hits.len() > 1 {
                        let previous = hits
                            .iter()
                            .position(|index| Some(*index) == ed.selected.get());
                        let next = previous.map_or(0, |index| {
                            if shift {
                                (index + hits.len() - 1) % hits.len()
                            } else {
                                (index + 1) % hits.len()
                            }
                        });
                        ed.select(Some(hits[next]));
                        return glib::Propagation::Stop;
                    }
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    if ed.pending_crop.get().is_some() {
                        ed.apply_crop();
                    } else {
                        ed.finish(Commit::Copy);
                    }
                    return glib::Propagation::Stop;
                }
                gdk::Key::space => {
                    if !ed.space_down.replace(true) {
                        ed.sync();
                    }
                    return glib::Propagation::Stop;
                }
                gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => {
                    ed.zoom_by(true, None);
                    return glib::Propagation::Stop;
                }
                gdk::Key::minus | gdk::Key::KP_Subtract => {
                    ed.zoom_by(false, None);
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
            let ch = key
                .to_lower()
                .to_unicode()
                .filter(char::is_ascii)
                .or_else(|| {
                    WidgetExt::display(&ed.win)
                        .translate_key(keycode, gdk::ModifierType::empty(), 0)
                        .and_then(|(key, _, _, _)| key.to_lower().to_unicode())
                });
            let Some(ch) = ch else {
                return glib::Propagation::Proceed;
            };
            match (ctrl, ch) {
                (true, 'z') if shift => ed.step_history(true),
                (true, 'z') => ed.step_history(false),
                (true, 'y') => ed.step_history(true),
                (true, 'd') => ed.duplicate_selected(),
                (true, 'c') => ed.finish(Commit::Copy),
                (true, 's') if shift => ed.finish(Commit::SaveBeside),
                (true, 'v') => ed.paste_image(),
                (true, 's') => ed.finish(Commit::Save),
                (true, '0') => ed.set_zoom(None, None),
                (true, '1') => ed.set_zoom(Some(1.0), None),
                (false, '0') if !alt => ed.set_zoom(None, None),
                (false, '1'..='6') if !alt => {
                    let index = (ch as usize).saturating_sub('1' as usize);
                    if let Some((_, c)) = SWATCHES.get(index) {
                        ed.apply(Restyle::Color(*c));
                    }
                }
                (false, 'f') if !alt => ed.toggle_maximized(),
                (false, 'g') if !alt => ed.toggle_frame(),
                (false, 's') if !alt => ed.apply(Restyle::Size(ed.size.get().next())),
                (false, '[') if !alt => ed.apply(Restyle::Size(ed.size.get().prev())),
                (false, ']') if !alt => ed.apply(Restyle::Size(ed.size.get().step_up())),
                (false, 'q') if !alt => ed.toggle_tool_lock(),
                (false, 'b') if shift && !alt => ed.auto_redact_secrets(),
                (false, 'c') if shift && !alt => ed.set_aspect(ed.crop_aspect.get().next()),
                (false, 'z') if !alt => ed.toggle_loupe(),
                (false, c) if !alt => match Tool::from_key(c) {
                    Some(tool) => ed.set_tool(tool),
                    None => return glib::Propagation::Proceed,
                },
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
    }
    win.add_controller(keys);

    let stage = GtkBox::new(Orientation::Vertical, 0);
    stage.add_css_class("qa-stage");
    stage.add_css_class("is-entering");
    if from_corner {
        stage.add_css_class("is-from-corner");
    }
    let closing_anim = Rc::new(Cell::new(false));
    let ready_to_close = Rc::new(Cell::new(false));
    {
        let keep = RefCell::new(Some(Rc::clone(&ed)));
        let stage_ref = stage.downgrade();
        let closing_anim = Rc::clone(&closing_anim);
        let ready_to_close = Rc::clone(&ready_to_close);
        win.connect_close_request(move |w| {
            if ready_to_close.get() {
                return glib::Propagation::Proceed;
            }
            if closing_anim.get() {
                return glib::Propagation::Stop;
            }
            let Some(ed) = keep.borrow().as_ref().cloned() else {
                return glib::Propagation::Proceed;
            };
            let dirty = *ed.history.borrow().current() != ed.initial
                || ed.pending_crop.get().is_some()
                || ed.typing.get()
                || ed.framed.get();
            if dirty
                && !ed.close_after_action.get()
                && !ed
                    .discard_prompt
                    .replace(Some(Instant::now()))
                    .is_some_and(|previous| previous.elapsed() < Duration::from_secs(4))
            {
                ed.say("Close again to discard", Some(4000));
                return glib::Propagation::Stop;
            }
            keep.take();
            ed.shutdown();
            if w.has_css_class("reduce-motion") {
                ready_to_close.set(true);
                return glib::Propagation::Proceed;
            }
            closing_anim.set(true);
            if let Some(st) = stage_ref.upgrade() {
                st.add_css_class("is-leaving");
            }
            let w_ref = w.downgrade();
            let ready = Rc::clone(&ready_to_close);
            glib::timeout_add_local_once(Duration::from_millis(160), move || {
                ready.set(true);
                if let Some(win) = w_ref.upgrade() {
                    win.close();
                }
            });
            glib::Propagation::Stop
        });
    }
    {
        let weak = Rc::downgrade(&ed);
        win.connect_maximized_notify(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.sync();
            }
        });
        let weak = Rc::downgrade(&ed);
        let stage_ref = stage.downgrade();
        win.connect_map(move |_| {
            if let Some(ed) = weak.upgrade() {
                ed.canvas.grab_focus();
                ed.sync();
                let current = (ed.win.width(), ed.win.height());
                float_on_hyprland(float_size(current, ed.win.default_size()));
            }
            let stage_ref = stage_ref.clone();
            glib::idle_add_local_once(move || {
                if let Some(st) = stage_ref.upgrade() {
                    st.remove_css_class("is-entering");
                }
            });
        });
    }

    let frame = Overlay::new();
    frame.set_hexpand(true);
    frame.set_vexpand(true);
    let surface = GtkBox::new(Orientation::Vertical, 0);
    surface.add_css_class("qa-surface");
    surface.append(&body);
    frame.set_child(Some(&surface));
    add_resize_handles(&win, &frame);
    stage.append(&frame);
    win.set_child(Some(&stage));
    let (width, height) = win.default_size();
    let (minimum_width, _, _, _) = body.measure(Orientation::Horizontal, -1);
    win.set_default_size(width.max(minimum_width), height);
    if let Some(img) = preloaded {
        ed.set_image(img);
        ed.say_dims();
        ed.say_hint();
        ed.sync();
        win.present();
        return;
    }

    ed.say_dims();
    ed.say_hint();
    ed.sync();
    win.present();

    let weak = Rc::downgrade(&ed);
    let path = ed.source.path.clone();
    glib::spawn_future_local(async move {
        let decoded = gio::spawn_blocking(move || Image::load(&path)).await;
        let Some(ed) = weak.upgrade().filter(|ed| ed.alive(token)) else {
            return;
        };
        match decoded {
            Ok(Ok(img)) => {
                ed.set_image(Arc::new(img));
                ed.say_dims();
                ed.sync();
                if let Some(kind) = ed.queued.take() {
                    ed.finish(kind);
                } else {
                    ed.say_hint();
                }
            }
            Ok(Err(error)) => {
                eprintln!("reaper-overlay: annotate decode failed: {error:#}");
                ed.unreadable.set(true);
                ed.queued.set(None);
                ed.say("Couldn't read this screenshot", None);
            }
            Err(_) => {
                ed.unreadable.set(true);
                ed.queued.set(None);
                ed.say("Couldn't read this screenshot", None);
            }
        }
    });
}

fn looks_like_secret_token(raw: &str) -> bool {
    let w = raw.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    });
    if w.len() < 12 {
        return false;
    }
    let prefixes = [
        "sk-", "gsk_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "AKIA", "AIza", "xoxb-", "xoxp-",
        "xoxa-", "eyJ",
    ];
    if prefixes.iter().any(|p| w.starts_with(p)) && w.len() >= 16 {
        return true;
    }
    let digits: usize = w.bytes().filter(u8::is_ascii_digit).count();
    if digits == 16 && w.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
        return true;
    }
    if w.len() >= 28 && !w.contains('/') && !w.contains('.') {
        let has_upper = w.bytes().any(|b| b.is_ascii_uppercase());
        let has_lower = w.bytes().any(|b| b.is_ascii_lowercase());
        let has_digit = w.bytes().any(|b| b.is_ascii_digit());
        let all_tok = w
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if all_tok && has_upper && has_lower && has_digit {
            return true;
        }
    }
    false
}

fn parse_tesseract_secret_boxes(tsv: &str, pad: f64) -> Vec<Area> {
    let mut out = Vec::new();
    for line in tsv.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 12 || cols[0] != "5" {
            continue;
        }
        let text = cols[11].trim();
        if !looks_like_secret_token(text) {
            continue;
        }
        let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
            cols[6].parse::<f64>(),
            cols[7].parse::<f64>(),
            cols[8].parse::<f64>(),
            cols[9].parse::<f64>(),
        ) else {
            continue;
        };
        if w <= 1.0 || h <= 1.0 {
            continue;
        }
        out.push(Area {
            x: (x - pad).max(0.0),
            y: (y - pad).max(0.0),
            w: w + pad * 2.0,
            h: h + pad * 2.0,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    type Res = std::result::Result<(), Box<dyn std::error::Error>>;

    /// A 64×48 image: left half pure red, right half a 1px black/white checkerboard.
    fn fixture() -> Image {
        let (w, h) = (64, 48);
        let stride = w * 4;
        let mut data = vec![0u8; stride * h];
        for y in 0..h {
            for (x, p) in data[y * stride..(y + 1) * stride]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                *p = if x < w / 2 {
                    u32::to_ne_bytes(0xffff_0000)
                } else if (x + y) % 2 == 0 {
                    u32::to_ne_bytes(0xff00_0000)
                } else {
                    u32::to_ne_bytes(0xffff_ffff)
                };
            }
        }
        Image {
            width: w as i32,
            height: h as i32,
            stride,
            data,
        }
    }

    fn pixel(s: &mut cairo::ImageSurface, x: usize, y: usize) -> u32 {
        let stride = s.stride() as usize;
        s.data()
            .ok()
            .and_then(|d| {
                let p: [u8; 4] = d[y * stride + x * 4..y * stride + x * 4 + 4]
                    .try_into()
                    .ok()?;
                Some(u32::from_ne_bytes(p))
            })
            .unwrap_or(0)
    }

    #[test]
    fn frame_surface_pads_and_rounds_the_framed_screenshot() -> Res {
        let (w, h) = (200, 120);
        let inner = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
        {
            let cr = cairo::Context::new(&inner)?;
            cr.set_source_rgb(1.0, 0.0, 0.0);
            cr.paint()?;
        }
        inner.flush();
        let pad = frame_pad_for(w, h);
        assert_eq!(pad, 32, "small shots get the minimum studio margin");
        assert_eq!(frame_pad_for(4000, 3000), 96, "large shots cap the margin");
        assert_eq!(frame_pad_for(1000, 1000), 60);

        let mut framed = frame_surface(&inner, pad)?;
        assert_eq!(
            (framed.width(), framed.height()),
            (w + pad * 2, h + pad * 2)
        );
        let red = 0xffff_0000u32;
        let (p, wu, hu) = (pad as usize, w as usize, h as usize);
        assert_eq!(
            pixel(&mut framed, p + wu / 2, p + hu / 2),
            red,
            "the shot itself is untouched"
        );
        assert_eq!(
            pixel(&mut framed, p + 30, p + 3),
            red,
            "edges stay sharp inside the border"
        );
        let corner = pixel(&mut framed, p, p);
        assert_ne!(corner, red, "the shot's corner is rounded off");
        assert_ne!(pixel(&mut framed, p + wu - 1, p + hu - 1), red);
        let backdrop = pixel(&mut framed, 0, 0);
        assert_eq!(backdrop >> 24, 0xff, "the studio backdrop is opaque");
        assert_ne!(backdrop, red);
        let below = pixel(&mut framed, p + wu / 2, p + hu + 6);
        let above = pixel(&mut framed, p + wu / 2, p - 6);
        let luma = |px: u32| ((px >> 16) & 0xff) + ((px >> 8) & 0xff) + (px & 0xff);
        assert!(
            luma(below) < luma(above) + 8,
            "the drop shadow falls below the shot"
        );

        let same = frame_surface(&inner, 0)?;
        assert_eq!((same.width(), same.height()), (w, h));
        Ok(())
    }

    fn mark(shape: Shape, color: Rgba) -> Mark {
        Mark {
            shape,
            color,
            size: Size::Medium,
        }
    }

    #[test]
    fn flatten_is_one_to_one_and_untouched_without_marks() -> Res {
        let img = fixture();
        let mut out = flatten(&img, &Snapshot::default())?;
        assert_eq!((out.width(), out.height()), (64, 48));
        assert_eq!(pixel(&mut out, 3, 3), 0xffff_0000);
        assert_eq!(pixel(&mut out, 40, 10), 0xff00_0000);
        assert_eq!(pixel(&mut out, 41, 10), 0xffff_ffff);
        Ok(())
    }

    #[test]
    fn redaction_destroys_every_original_pixel_inside_and_spares_outside() -> Res {
        let img = fixture();
        let area = Area {
            x: 32.0,
            y: 0.0,
            w: 32.0,
            h: 48.0,
        };
        let snap = Snapshot {
            marks: vec![mark(
                Shape::Redact {
                    area,
                    style: Redact::Pixelate,
                },
                SWATCHES[0].1,
            )],
            crop: None,
        };
        let mut out = flatten(&img, &snap)?;
        let [(cols, _), _, _] = redaction_cell_sizes(64, 48);
        assert!(64 / cols >= 12, "blocks of {} px", 64 / cols);
        let mut seen = std::collections::HashSet::new();
        let corner = |x: usize, y: usize| (!(37..=58).contains(&x)) && (!(5..=42).contains(&y));
        for y in 0..48 {
            for x in 32..64 {
                if corner(x, y) {
                    continue;
                }
                let p = pixel(&mut out, x, y);
                assert!(
                    p != 0xff00_0000 && p != 0xffff_ffff,
                    "({x},{y}) still holds an original checker pixel"
                );
                seen.insert(p);
            }
        }
        assert!(
            seen.len() <= 16,
            "mosaic has {} distinct colours",
            seen.len()
        );
        assert_eq!(pixel(&mut out, 31, 20), 0xffff_0000, "outside stays");
        assert_eq!(img.data, fixture().data, "source pixels aren't modified");
        let mut again = flatten(&img, &snap)?;
        assert_eq!(
            pixel(&mut again, 40, 20),
            pixel(&mut out, 40, 20),
            "deterministic"
        );
        Ok(())
    }

    #[test]
    fn redaction_cells_are_made_only_for_pixelate_or_blur() {
        let area = Area::full(10, 10);
        let redact = |style| Mark {
            shape: Shape::Redact { area, style },
            color: SWATCHES[0].1,
            size: Size::Medium,
        };
        let arrow = mark(
            Shape::Arrow {
                from: (0.0, 0.0),
                to: (5.0, 5.0),
            },
            SWATCHES[0].1,
        );
        assert!(
            !needs_redaction_cells(std::iter::empty(), Tool::Arrow, Redact::Pixelate),
            "opening a screenshot makes no grids"
        );
        assert!(!needs_redaction_cells([&arrow], Tool::Pen, Redact::Blur));
        let solid = redact(Redact::Solid);
        assert!(
            !needs_redaction_cells([&solid], Tool::Redact, Redact::Solid),
            "a solid bar never samples the picture"
        );
        assert!(needs_redaction_cells(
            std::iter::empty(),
            Tool::Redact,
            Redact::Blur
        ));
        let blur = redact(Redact::Pixelate);
        assert!(needs_redaction_cells(
            [&arrow, &blur],
            Tool::Arrow,
            Redact::Solid
        ));
    }

    #[test]
    fn preview_scales_quickly_while_moving_and_settles_smooth() {
        assert_eq!(view_filter(0.4, true), cairo::Filter::Bilinear);
        assert_eq!(view_filter(0.4, false), cairo::Filter::Good);
        assert_eq!(view_filter(1.0, true), cairo::Filter::Nearest);
        assert_eq!(view_filter(3.0, false), cairo::Filter::Nearest);
        let key = |size: (i32, i32), smooth| ViewKey {
            blurs: Vec::new(),
            visible: Area::full(100, 100),
            size,
            smooth,
        };
        assert!(
            key((50, 50), true).serves(&key((50, 50), false)),
            "a settled render is kept through the next gesture"
        );
        assert!(
            !key((50, 50), false).serves(&key((50, 50), true)),
            "a quick render is replaced once the gesture settles"
        );
        assert!(
            !key((50, 50), true).serves(&key((51, 50), true)),
            "a resize renders at the new size"
        );
    }

    #[test]
    fn placed_picture_surfaces_are_released_after_export_and_close() -> Res {
        let pixels = Arc::new(fixture());
        let placed = Inserted(Arc::clone(&pixels));
        inserted_surface(&placed)?;
        assert_eq!(inserted_surfaces_cached(), 1);
        let snap = Snapshot {
            marks: vec![mark(
                Shape::Image {
                    area: Area::full(16, 12),
                    pixels: placed.clone(),
                },
                SWATCHES[0].1,
            )],
            crop: None,
        };
        flatten(&fixture(), &snap)?;
        assert_eq!(
            inserted_surfaces_cached(),
            0,
            "an export keeps no copy of a placed picture on its thread"
        );
        inserted_surface(&placed)?;
        drop((snap, placed, pixels));
        prune_inserted_surfaces();
        assert_eq!(
            inserted_surfaces_cached(),
            0,
            "closing the editor frees pictures nothing holds"
        );
        Ok(())
    }

    #[test]
    fn maximized_preview_runs_edge_to_edge_on_an_opaque_studio_surface() {
        assert_eq!(well_radius(true), 0.0, "maximized: square, edge to edge");
        assert_eq!(well_radius(false), WELL_RADIUS);
        for theme in [GlassTheme::Dark, GlassTheme::Light] {
            assert_eq!(
                well_fill(theme).a,
                1.0,
                "the well never shows the wallpaper"
            );
        }
        let css = include_str!("theme.css");
        let rule = |selector: &str| {
            let start = css.find(&format!("\n{selector} {{"));
            assert!(start.is_some(), "theme.css has no `{selector}` rule");
            let body = &css[start.unwrap_or(0)..];
            body[..body.find('}').unwrap_or(body.len())].to_owned()
        };
        let surface = rule(".shot-pin-surface");
        assert!(surface.contains("background-color: #111216;"));
        assert!(surface.contains("background-image: none;"));
        assert!(surface.contains("border: 1px solid rgba(255, 255, 255, 0.08);"));
        let light = rule(".theme-light .shot-pin-surface");
        assert!(light.contains("background-color: #f4f4f6;"));
        let maximized = rule(".reaper-annotate-window.is-maximized .qa-surface");
        assert!(maximized.contains("border-radius: 0;"));
        assert!(maximized.contains("border: none;"));
        assert!(rule(".reaper-annotate-window.is-maximized .qa-body").contains("padding: 0;"));
        let source = include_str!("quick_annotate.rs");
        assert!(
            !source.contains(&["glass::glass_", "surface("].concat()),
            "Quick Annotate paints no software glass behind its window"
        );
    }

    #[test]
    fn redaction_cells_are_image_aligned_means() -> Res {
        let img = fixture();
        let mut cells = average_down(&img, (4, 3))?;
        let mut at = |x: usize, y: usize| pixel(&mut cells, x, y);
        assert_eq!(at(0, 0), 0xffff_0000, "an all-red cell stays red");
        for (x, y) in [(2, 0), (3, 1), (2, 2)] {
            let p = at(x, y);
            assert!(
                (0x7f..=0x80).contains(&(p & 0xff)),
                "a checker cell is its mean grey: {p:#x}"
            );
        }
        Ok(())
    }

    #[test]
    fn arrow_and_rect_paint_their_colour_where_expected() -> Res {
        let blue = SWATCHES[3].1;
        let img = Image::from_surface(&cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            400,
            300,
        )?)?;
        let snap = Snapshot {
            marks: vec![
                mark(
                    Shape::Arrow {
                        from: (40.0, 150.0),
                        to: (360.0, 150.0),
                    },
                    blue,
                ),
                mark(
                    Shape::Rect(Area {
                        x: 100.0,
                        y: 30.0,
                        w: 200.0,
                        h: 60.0,
                    }),
                    SWATCHES[0].1,
                ),
                mark(
                    Shape::Highlight(Area {
                        x: 20.0,
                        y: 220.0,
                        w: 100.0,
                        h: 40.0,
                    }),
                    SWATCHES[1].1,
                ),
            ],
            crop: None,
        };
        let mut out = flatten(&img, &snap)?;
        let argb = |p: u32| ((p >> 24) as u8, (p >> 16) as u8, (p >> 8) as u8, p as u8);
        let (a, r, g, b) = argb(pixel(&mut out, 200, 150));
        let ink = blue;
        let channel = |value: f64| (value * 255.0).round() as u8;
        assert_eq!(
            (a, r, g, b),
            (255, channel(ink.r), channel(ink.g), channel(ink.b))
        );
        let (a, _, _, _) = argb(pixel(&mut out, 350, 150));
        assert_eq!(a, 255, "arrow head near the tip");
        let (a, _, _, _) = argb(pixel(&mut out, 200, 100));
        assert!(a < 140, "only a soft shadow below the shaft, got {a}");
        assert_eq!(
            argb(pixel(&mut out, 200, 20)).0,
            0,
            "nothing far from the marks"
        );
        let (a, r, _, _) = argb(pixel(&mut out, 200, 30));
        assert!(a == 255 && r > 240, "rect stroke on its top edge");
        assert_eq!(argb(pixel(&mut out, 200, 60)).0, 0, "rect is hollow");
        let (a, ..) = argb(pixel(&mut out, 70, 240));
        assert!((80..=110).contains(&a), "highlight is translucent: {a}");
        Ok(())
    }

    #[test]
    fn crop_cuts_the_flattened_image_without_scaling() -> Res {
        let img = fixture();
        let snap = Snapshot {
            marks: Vec::new(),
            crop: Some(Area {
                x: 30.0,
                y: 4.0,
                w: 10.0,
                h: 6.0,
            }),
        };
        let mut out = flatten(&img, &snap)?;
        assert_eq!((out.width(), out.height()), (10, 6));
        assert_eq!(pixel(&mut out, 0, 0), 0xffff_0000);
        assert_eq!(pixel(&mut out, 2, 0), 0xff00_0000);
        assert_eq!(pixel(&mut out, 3, 0), 0xffff_ffff);
        let png = encode_png(&out)?;
        let decoded = cairo::ImageSurface::create_from_png(&mut io::Cursor::new(png))?;
        assert_eq!((decoded.width(), decoded.height()), (10, 6));
        Ok(())
    }

    #[test]
    fn undo_and_redo_walk_every_edit_and_new_edits_drop_redo() {
        let mut h = History::default();
        assert!(!h.can_undo() && !h.can_redo());
        let red = SWATCHES[0].1;
        let rect = |x| {
            mark(
                Shape::Rect(Area {
                    x,
                    y: 0.0,
                    w: 5.0,
                    h: 5.0,
                }),
                red,
            )
        };
        h.push(rect(1.0));
        h.push(rect(2.0));
        h.set_crop(Some(Area::full(10, 10)));
        assert_eq!(h.current().marks.len(), 2);
        assert!(h.undo());
        assert_eq!(h.current().crop, None);
        assert!(h.undo());
        assert_eq!(h.current().marks, vec![rect(1.0)]);
        assert!(h.redo());
        assert_eq!(h.current().marks.len(), 2);
        assert!(h.can_redo());
        h.push(rect(3.0));
        assert!(!h.can_redo(), "a new edit drops the redo stack");
        assert!(h.undo() && h.undo() && h.undo());
        assert!(h.current().marks.is_empty());
        assert!(!h.undo());
        h.set_crop(None);
        assert!(h.can_redo(), "a no-op edit keeps the redo stack");
        for i in 0..(HISTORY_CAP + 20) {
            h.push(rect(i as f64));
        }
        let mut n = 0;
        while h.undo() {
            n += 1;
        }
        assert_eq!(n, HISTORY_CAP);
    }

    #[test]
    fn auto_redact_detects_secret_word_boxes() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t10\t20\t40\t16\t95\tHello\n\
5\t1\t1\t1\t1\t2\t100\t200\t240\t18\t92\tsk-proj-AbCdEf1234567890XyZ\n\
5\t1\t1\t1\t1\t3\t100\t240\t180\t18\t91\tAKIAIOSFODNN7EXAMPLE\n\
5\t1\t1\t1\t1\t4\t100\t280\t140\t18\t94\thttps://example.com/docs\n";
        let boxes = parse_tesseract_secret_boxes(tsv, 4.0);
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].x, 96.0);
        assert_eq!(boxes[0].y, 196.0);
        assert_eq!(boxes[0].w, 248.0);
        assert_eq!(boxes[0].h, 26.0);
    }

    #[test]
    fn shortcuts_and_tools_round_trip() {
        for (tool, key) in Tool::ALL.into_iter().zip([
            'v', 'a', 'd', 'r', 'o', 'p', 'm', 'h', 'l', 'b', 't', 'n', 'i', 'c',
        ]) {
            assert_eq!(Tool::from_key(key), Some(tool));
            assert!(tool.title().ends_with(key.to_ascii_uppercase()));
        }
        assert_eq!(Tool::from_key('x'), None);
        assert_eq!(Size::Small.next().next().next(), Size::Small);
        let px = Redact::default();
        for tool in [
            Tool::Select,
            Tool::Text,
            Tool::Step,
            Tool::Image,
            Tool::Crop,
        ] {
            assert!(Shape::dragged(tool, (0.0, 0.0), (9.0, 9.0), px).is_none());
        }
        assert!(Tool::Step.is_click() && Tool::Text.is_click() && !Tool::Crop.is_click());
        let tap = Shape::dragged(Tool::Rect, (5.0, 5.0), (6.0, 6.0), px);
        assert!(tap.is_some_and(|s| !s.is_meaningful(3.0)));
        assert_eq!(
            Shape::dragged(Tool::Redact, (0.0, 0.0), (9.0, 9.0), Redact::Solid),
            Some(Shape::Redact {
                area: Area::between((0.0, 0.0), (9.0, 9.0)),
                style: Redact::Solid
            })
        );
        let dot = Shape::dragged(Tool::Pen, (5.0, 5.0), (5.0, 5.0), px);
        assert_eq!(dot, Some(Shape::Pen(vec![(5.0, 5.0)])));
        assert!(dot.is_some_and(|s| !s.is_meaningful(3.0)));
        assert!(Tool::Text.hint().contains("Double-click to edit"));
        assert!(!Tool::Text.hint().contains("label goes"));
    }

    #[test]
    fn every_tool_has_its_own_key_and_says_it_on_switch() {
        let keys: std::collections::HashSet<char> = Tool::ALL.iter().map(|t| t.key()).collect();
        assert_eq!(keys.len(), Tool::ALL.len());
        for taken in ['f', 'g', 's', 'z'] {
            assert!(!keys.contains(&taken), "{taken} is a command key");
        }
        for tool in Tool::ALL {
            let key = tool.key().to_ascii_uppercase();
            assert!(tool
                .status()
                .starts_with(&format!("{} · {key}", tool.name())));
            assert!(tool.title().starts_with(tool.name()));
        }
    }

    #[test]
    fn shift_snaps_lines_to_45_degrees() {
        let near =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9;
        assert!(near(
            constrain(Tool::Line, (0.0, 0.0), (10.0, 1.0)),
            (10.0f64.hypot(1.0), 0.0)
        ));
        let d = constrain(Tool::Line, (0.0, 0.0), (10.0, 9.0));
        assert!((d.0 - d.1).abs() < 1e-9 && d.0 > 0.0);
        let line = Shape::Line {
            from: (0.0, 0.0),
            to: (10.0, 0.0),
        };
        let bent = line.reshaped(Handle::To, (8.0, 7.0), true);
        assert!(matches!(bent, Shape::Line { to, .. } if (to.0 - to.1).abs() < 1e-9));
    }

    #[test]
    fn a_line_saves_as_a_two_point_pen_and_loads_back_as_a_line() {
        let line = mark(
            Shape::Line {
                from: (8.0, 6.0),
                to: (40.0, 30.0),
            },
            SWATCHES[1].1,
        );
        let snap = Snapshot {
            marks: vec![line.clone()],
            crop: None,
        };
        let items = editable_annotations(&snap, [0, 0, 64, 48]);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "pen");
        assert_eq!(items[0].points.as_ref().map(Vec::len), Some(2));
        let back = load_mark(&items[0], (64, 48)).map(|m| m.shape);
        assert_eq!(back, Some(line.shape));
        let mut longer = items[0].clone();
        if let Some(points) = longer.points.as_mut() {
            points.push(AnnotationPoint { x: 0.9, y: 0.9 });
        }
        assert!(matches!(
            load_mark(&longer, (64, 48)).map(|m| m.shape),
            Some(Shape::Pen(p)) if p.len() == 3
        ));
    }

    #[test]
    fn the_lazy_brush_waits_inside_its_radius_and_follows_by_the_excess() {
        assert_eq!(lazy_follow((0.0, 0.0), (2.0, 0.0), 2.5), (0.0, 0.0));
        let p = lazy_follow((0.0, 0.0), (10.0, 0.0), 2.5);
        assert!((p.0 - 7.5).abs() < 1e-9 && p.1.abs() < 1e-9);
    }

    #[test]
    fn smoothing_keeps_the_ends_irons_out_jitter_and_bounds_the_points() {
        let jittery: Vec<(f64, f64)> = (0..=200)
            .map(|i| {
                let x = f64::from(i);
                (x, if i % 2 == 0 { 0.6 } else { -0.6 })
            })
            .collect();
        let smooth = smooth_stroke(&jittery, 0.5);
        assert_eq!(smooth.first(), jittery.first());
        assert_eq!(smooth.last(), jittery.last());
        assert!(smooth.len() < 20, "{} points", smooth.len());
        let worst = smooth[1..smooth.len() - 1]
            .iter()
            .map(|p| p.1.abs())
            .fold(0.0, f64::max);
        assert!(worst < 0.6, "jitter left: {worst}");
        let spiral: Vec<(f64, f64)> = (0..20_000)
            .map(|i| {
                let t = f64::from(i) * 0.01;
                (t * t.cos() * 10.0, t * t.sin() * 10.0)
            })
            .collect();
        let kept = smooth_stroke(&spiral, 0.01);
        assert!(kept.len() <= MAX_STROKE_POINTS, "{}", kept.len());
        assert_eq!(kept.first(), spiral.first());
        assert_eq!(kept.last(), spiral.last());
        assert_eq!(smooth_stroke(&[(1.0, 1.0), (2.0, 2.0)], 0.5).len(), 2);
    }

    #[test]
    fn crop_aspects_hold_their_ratio_inside_the_view() {
        let view = Area::full(400, 300);
        for aspect in CropAspect::ALL {
            let Some(ratio) = aspect.ratio() else {
                continue;
            };
            for (a, b) in [
                ((50.0, 50.0), (390.0, 120.0)),
                ((350.0, 250.0), (10.0, 240.0)),
                ((200.0, 150.0), (900.0, 900.0)),
            ] {
                let r = aspect_area(a, b, ratio, Some(view));
                assert!((r.w / r.h - ratio).abs() < 1e-6, "{aspect:?} {r:?}");
                assert!(r.x >= -1e-9 && r.y >= -1e-9, "{r:?}");
                assert!(
                    r.x + r.w <= 400.0 + 1e-9 && r.y + r.h <= 300.0 + 1e-9,
                    "{r:?}"
                );
                assert!(r.contains(a, 1e-6), "the press point stays a corner");
            }
            let c = centered_aspect(view, ratio);
            assert!((c.w / c.h - ratio).abs() < 1e-6);
            assert!(c.w <= 400.0 + 1e-9 && c.h <= 300.0 + 1e-9);
            assert!(
                (c.x + c.w * 0.5 - 200.0).abs() < 1e-9 && (c.y + c.h * 0.5 - 150.0).abs() < 1e-9
            );
        }
        let mut aspect = CropAspect::Free;
        for _ in 0..CropAspect::ALL.len() {
            aspect = aspect.next();
        }
        assert_eq!(aspect, CropAspect::Free);
    }

    fn solid(w: i32, h: i32, argb: u32) -> Image {
        let stride = usize::try_from(w).unwrap_or(0) * 4;
        let data = std::iter::repeat_n(argb.to_ne_bytes(), usize::try_from(w * h).unwrap_or(0))
            .flatten()
            .collect();
        Image {
            width: w,
            height: h,
            stride,
            data,
        }
    }

    #[test]
    fn a_placed_picture_keeps_its_shape_unless_shift_frees_it() {
        let picture = Inserted(Arc::new(solid(40, 20, 0xff00_ff00)));
        let shape = Shape::Image {
            area: Area {
                x: 10.0,
                y: 10.0,
                w: 40.0,
                h: 20.0,
            },
            pixels: picture.clone(),
        };
        let area_of = |shift| match shape.reshaped(Handle::Corner(3), (90.0, 22.0), shift) {
            Shape::Image { area, .. } => Some(area),
            _ => None,
        };
        assert!(area_of(false).is_some_and(|a| (a.w / a.h - 2.0).abs() < 1e-9));
        assert!(area_of(true).is_some_and(|a| (a.w, a.h) == (80.0, 12.0)));
        let placed = placed_area(&picture.0, Area::full(200, 100));
        assert!(placed.w <= 100.0 && placed.h <= 50.0);
        assert!((placed.x + placed.w * 0.5 - 100.0).abs() < 1e-9);
        let small = placed_area(&solid(10, 10, 0), Area::full(200, 100));
        assert_eq!((small.w, small.h), (10.0, 10.0), "never scaled up");
        assert_ne!(picture, Inserted(Arc::new(solid(40, 20, 0xff00_ff00))));
        assert_eq!(picture, picture.clone());
    }

    #[test]
    fn markers_and_pictures_burn_into_the_base_and_stay_out_of_the_studio_marks() -> Res {
        let img = solid(64, 48, 0xffff_ffff);
        let snap = Snapshot {
            marks: vec![
                mark(Shape::Marker(vec![(4.0, 8.0), (30.0, 8.0)]), SWATCHES[0].1),
                mark(
                    Shape::Image {
                        area: Area {
                            x: 40.0,
                            y: 30.0,
                            w: 16.0,
                            h: 12.0,
                        },
                        pixels: Inserted(Arc::new(solid(8, 6, 0xff00_00ff))),
                    },
                    SWATCHES[0].1,
                ),
                mark(
                    Shape::Arrow {
                        from: (10.0, 40.0),
                        to: (30.0, 40.0),
                    },
                    SWATCHES[1].1,
                ),
            ],
            crop: None,
        };
        let items = editable_annotations(&snap, [0, 0, 64, 48]);
        assert_eq!(
            items.iter().map(|i| i.kind.as_str()).collect::<Vec<_>>(),
            ["arrow"]
        );
        let mut base = render_pixels(&img, &snap, false)?;
        assert_eq!(
            pixel(&mut base, 48, 36),
            0xff00_00ff,
            "the picture is in the base"
        );
        let marked = pixel(&mut base, 16, 8);
        assert_ne!(marked, 0xffff_ffff, "the marker is in the base");
        assert_eq!(
            pixel(&mut base, 20, 40),
            0xffff_ffff,
            "the arrow stays editable"
        );
        let mut flat = render_pixels(&img, &snap, true)?;
        assert_ne!(pixel(&mut flat, 20, 40), 0xffff_ffff);
        assert!(
            snap.redactions().is_empty(),
            "no baked-redaction flag for burns"
        );
        Ok(())
    }

    #[test]
    fn a_marker_is_translucent_and_even_where_it_crosses_itself() -> Res {
        let img = solid(64, 48, 0xffff_ffff);
        let snap = Snapshot {
            marks: vec![mark(
                Shape::Marker(vec![(4.0, 20.0), (60.0, 20.0), (60.0, 21.0), (4.0, 21.0)]),
                SWATCHES[4].1,
            )],
            crop: None,
        };
        let mut out = render_pixels(&img, &snap, true)?;
        let p = pixel(&mut out, 30, 20);
        let g = (p >> 8) & 0xff;
        assert!(g > 100 && g < 230, "see-through ink, got {p:08x}");
        assert_eq!(pixel(&mut out, 50, 20), p, "an overlap doesn't darken");
        Ok(())
    }

    #[test]
    fn history_never_drops_the_current_picture_or_the_redo_branch() {
        let dot = |i: usize| {
            mark(
                Shape::Step {
                    at: (i as f64, 0.0),
                    n: 1,
                },
                SWATCHES[0].1,
            )
        };
        let mut h = History::default();
        for i in 0..HISTORY_CAP + 40 {
            h.push(dot(i));
        }
        assert_eq!(h.current().marks.len(), HISTORY_CAP + 40);
        let mut undone = 0;
        while h.undo() {
            undone += 1;
        }
        assert_eq!(undone, HISTORY_CAP);
        assert_eq!(
            h.current().marks.len(),
            40,
            "the oldest steps go, never the newest"
        );
        let mut redone = 0;
        while h.redo() {
            redone += 1;
        }
        assert_eq!(redone, HISTORY_CAP);
        assert_eq!(h.current().marks.len(), HISTORY_CAP + 40);
        h.undo();
        h.undo();
        let before = h.current().clone();
        let same = h.current().marks[0].clone();
        assert!(!h.replace(0, same), "a no-op isn't an edit");
        assert!(!h.restyle(usize::MAX, Restyle::Size(Size::Large)));
        assert!(!h.remove(usize::MAX));
        assert!(h.can_redo(), "a no-op keeps the redo branch");
        assert_eq!(*h.current(), before);
        assert!(h.redo() && h.redo() && !h.redo());
        for _ in 0..HISTORY_CAP {
            h.undo();
        }
        for _ in 0..HISTORY_CAP {
            h.redo();
        }
        assert!(h.undo.len() <= HISTORY_CAP);
    }

    /// Headless pictures of the new marks for review (`REAPER_PROOF_DIR`).
    mod proof {
        use super::*;

        fn page(
            w: i32,
            h: i32,
            dark: bool,
        ) -> std::result::Result<Image, Box<dyn std::error::Error>> {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h)?;
            {
                let cr = cairo::Context::new(&surface)?;
                let (bg, ink) = if dark { (0.09, 0.78) } else { (0.97, 0.22) };
                cr.set_source_rgb(bg, bg, bg + 0.01);
                cr.paint()?;
                cr.set_source_rgb(ink, ink, ink);
                for row in 0..9 {
                    let y = 36.0 + f64::from(row) * 34.0;
                    let len = 260.0 + f64::from((row * 97) % 300);
                    glass::rounded_rect(&cr, 40.0, y, len, 10.0, 5.0);
                    cr.fill()?;
                }
            }
            surface.flush();
            Ok(Image::from_surface(&surface)?)
        }

        #[test]
        fn new_marks_render_on_light_and_dark() -> Res {
            let Some(dir) = std::env::var_os("REAPER_PROOF_DIR").map(PathBuf::from) else {
                return Ok(());
            };
            fs::create_dir_all(&dir)?;
            for dark in [false, true] {
                let img = page(760, 360, dark)?;
                let picture = Image::from_surface(&{
                    let s = cairo::ImageSurface::create(cairo::Format::ARgb32, 160, 100)?;
                    {
                        let cr = cairo::Context::new(&s)?;
                        let g = cairo::LinearGradient::new(0.0, 0.0, 160.0, 100.0);
                        g.add_color_stop_rgb(0.0, 0.36, 0.42, 0.95);
                        g.add_color_stop_rgb(1.0, 0.95, 0.45, 0.62);
                        cr.set_source(&g)?;
                        cr.paint()?;
                    }
                    s
                })?;
                let wobble: Vec<(f64, f64)> = (0..120)
                    .map(|i| {
                        let t = f64::from(i);
                        (
                            60.0 + t * 2.6,
                            108.0 + (t * 0.37).sin() * 1.6 + (t * 2.1).cos() * 0.9,
                        )
                    })
                    .collect();
                let marks = vec![
                    mark(Shape::Marker(smooth_stroke(&wobble, 0.5)), SWATCHES[0].1),
                    mark(
                        Shape::Line {
                            from: (40.0, 300.0),
                            to: constrain(Tool::Line, (40.0, 300.0), (330.0, 210.0)),
                        },
                        SWATCHES[1].1,
                    ),
                    mark(
                        Shape::Arrow {
                            from: (420.0, 300.0),
                            to: (520.0, 200.0),
                        },
                        SWATCHES[3].1,
                    ),
                    mark(
                        Shape::Image {
                            area: placed_area(&picture, Area::full(760, 360)).inflate(-8.0),
                            pixels: Inserted(Arc::new(picture.clone())),
                        },
                        SWATCHES[0].1,
                    ),
                ];
                let snap = Snapshot { marks, crop: None };
                let out = flatten(&img, &snap)?;
                let name = if dark {
                    "qa-new-marks-dark.png"
                } else {
                    "qa-new-marks-light.png"
                };
                let mut file = File::create(dir.join(name))?;
                out.write_to_png(&mut file)?;
            }
            Ok(())
        }
    }

    #[test]
    fn canvas_keeps_aspect_inside_82_percent_and_the_caps() {
        let (w, h) = canvas_size((2560, 1440), (1920, 1200));
        assert!(w as f64 <= MAX_W - 2.0 * PAD && h as f64 <= MAX_H - 2.0 * PAD - TOOLBAR_H);
        assert!(((w as f64 / h as f64) - 16.0 / 9.0).abs() < 0.01, "{w}x{h}");
        let (w, h) = canvas_size((4000, 3000), (1280, 720));
        assert!(w as f64 <= 1280.0 * SCREEN_SHARE && h as f64 <= 720.0 * SCREEN_SHARE);
        assert_eq!(
            canvas_size((40, 30), (1920, 1080)),
            (536, 310),
            "never below the minimum"
        );
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> io::Result<Self> {
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir()
                .join(format!("reaper-qa-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn folders(root: &Path) -> io::Result<Folders> {
        let folders = Folders {
            media: root.join("media"),
            pictures: root.join("Screenshots"),
            umask: 0o022,
        };
        fs::create_dir_all(&folders.media)?;
        fs::create_dir_all(&folders.pictures)?;
        Ok(folders)
    }

    #[test]
    fn layered_save_recovers_with_burned_redaction_and_editable_marks() -> Res {
        let root = TempDir::new("layered")?;
        let folders = folders(&root.0)?;
        let media = folders.media.join("shot-layered.png");
        let picture = folders.pictures.join("Reaper_layered.png");
        let source = Source {
            path: media.clone(),
            media: Some(media.clone()),
            picture: Some(picture.clone()),
            project_id: Some("shot-layered".into()),
            draft: false,
        };
        let img = fixture();
        let crop = Area {
            x: 4.0,
            y: 4.0,
            w: 56.0,
            h: 40.0,
        };
        let red = SWATCHES[0].1;
        let snap = Snapshot {
            crop: Some(crop),
            marks: vec![
                mark(
                    Shape::Redact {
                        area: Area {
                            x: 6.0,
                            y: 6.0,
                            w: 12.0,
                            h: 12.0,
                        },
                        style: Redact::Solid,
                    },
                    red,
                ),
                mark(
                    Shape::Arrow {
                        from: (12.0, 28.0),
                        to: (46.0, 28.0),
                    },
                    red,
                ),
                mark(label((32.0, 10.0), "Safe", TextFont::Mono, false), red),
            ],
        };
        let flat = encode_png(&flatten(&img, &snap)?)?;
        let base = encode_png(&render_pixels(&img, &snap, false)?)?;
        let annotations = editable_annotations(&snap, crop_pixels(&img, &snap));
        let project = ScreenshotProject {
            id: String::new(),
            revision: 0,
            title: "Layered capture".into(),
            created_at: String::new(),
            image_path: String::new(),
            picture_path: None,
            ocr_text: None,
            width: 56,
            height: 40,
            backdrop: Default::default(),
            frame: Default::default(),
            annotations,
            crop: None,
            baked_redactions: false,
        };
        fs::write(&picture, encode_png(&flatten(&img, &Snapshot::default())?)?)?;
        fs::create_dir(&media)?;
        assert!(commit_store(
            &flat,
            &source,
            &folders,
            "layered",
            "shot-layered",
            Some(LayeredSave {
                base: &base,
                project,
                expected_revision: None
            }),
        )
        .is_err());
        assert_eq!(fs::read(&picture)?, flat);
        fs::remove_dir(&media)?;
        recover_locked(&folders)?;
        assert!(!folders.media.join(JOURNAL).exists());
        let base_image = Image::load(&media)?;
        let handout = Image::load(&picture)?;
        assert_eq!(pixel_of(&base_image, 6, 6), 0xff00_0000);
        assert_eq!(pixel_of(&handout, 6, 6), 0xff00_0000);
        assert_eq!(pixel_of(&base_image, 17, 24), 0xffff_0000);
        assert_ne!(pixel_of(&handout, 17, 24), pixel_of(&base_image, 17, 24));
        let ReaperProject::Screenshot(saved) =
            load_project(&root.0.join("projects"), "shot-layered")?
        else {
            return Err("expected screenshot project".into());
        };
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.image_path, media.to_string_lossy());
        assert_eq!(saved.picture_path.as_deref(), picture.to_str());
        assert_eq!(saved.annotations.len(), 2);
        assert_eq!(saved.annotations[0].kind, "arrow");
        assert_eq!(saved.annotations[0].x1, 8.0 / 56.0);
        assert_eq!(saved.annotations[1].font.as_deref(), Some("mono"));
        assert_eq!(saved.annotations[1].pill, Some(false));
        let arrow = load_mark(&saved.annotations[0], (56, 40)).ok_or("missing editable arrow")?;
        assert_eq!(
            arrow.shape,
            Shape::Arrow {
                from: (8.0, 24.0),
                to: (42.0, 24.0)
            }
        );
        Ok(())
    }

    #[test]
    fn commit_overwrites_exactly_the_tracked_copies() -> Res {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new("store")?;
        let folders = folders(&root.0)?;
        let shot = folders.media.join("shot-1.png");
        let twin = folders.pictures.join("Reaper_20270101_000000.png");
        let lookalike = folders.pictures.join("Reaper_20270101_000001.png");
        fs::write(&shot, b"secret!")?;
        fs::write(&twin, b"secret!")?;
        fs::write(&lookalike, b"secret!")?;
        let source = Source {
            path: shot.clone(),
            media: Some(shot.clone()),
            picture: Some(twin.clone()),
            project_id: Some("shot-1".into()),
            draft: false,
        };

        let stored = commit_store(
            b"annotated",
            &source,
            &folders,
            "20270101_000009",
            "shot-9",
            None,
        )?;
        assert_eq!(
            stored,
            Stored {
                media: shot.clone(),
                picture: twin.clone(),
                project_id: "shot-1".into(),
                fresh: false,
            }
        );
        assert_eq!(fs::read(&shot)?, b"annotated");
        assert_eq!(
            fs::read(&twin)?,
            b"annotated",
            "the tracked twin is replaced"
        );
        assert_eq!(
            fs::read(&lookalike)?,
            b"secret!",
            "a same-size, same-time file is never guessed to be the twin"
        );
        let mode =
            |p: &Path| -> io::Result<u32> { Ok(fs::metadata(p)?.permissions().mode() & 0o777) };
        assert_eq!(mode(&shot)?, 0o600, "Reaper's own copy stays private");
        assert_eq!(mode(&provenance::links_path(&shot))?, 0o600);
        assert_eq!(
            mode(&twin)?,
            0o644,
            "the Pictures copy is readable like any saved picture"
        );
        assert_eq!(
            provenance::read_links(&shot).and_then(|l| l.picture),
            Some(twin)
        );

        let outside = root.0.join("elsewhere.png");
        fs::write(&outside, b"x")?;
        let ext = Source {
            path: outside.clone(),
            ..Source::default()
        };
        let stored = commit_store(b"fresh", &ext, &folders, "20270101_000010", "shot-10", None)?;
        assert_eq!(stored.media, folders.media.join("shot-10.png"));
        assert!(stored.fresh);
        assert_eq!(stored.project_id, "shot-10");
        assert_eq!(
            fs::read(&outside)?,
            b"x",
            "files outside Reaper are left alone"
        );
        assert_eq!(
            fs::read(folders.pictures.join("Screenshot_20270101_000010.png"))?,
            b"fresh"
        );
        assert_eq!(
            mode(&folders.pictures.join("Screenshot_20270101_000010.png"))?,
            0o644
        );
        assert_eq!(mode(&stored.media)?, 0o600);
        Ok(())
    }

    #[test]
    fn annotate_keeps_the_raw_shot_and_saves_the_edit_over_it_or_beside_it() -> Res {
        let root = TempDir::new("raw-kept")?;
        let shot = crate::freeze_shot::tests::shot_folders(&root.0);
        let folders = Folders {
            media: shot.media.clone(),
            pictures: shot.pictures.clone(),
            umask: 0o022,
        };
        let raw = encode_png(&cairo::ImageSurface::create(cairo::Format::ARgb32, 6, 4)?)?;
        let now = glib::DateTime::from_local(2027, 3, 4, 5, 6, 7.0)?;
        let source = crate::freeze_shot::store_in(
            &shot,
            &raw,
            &now,
            crate::freeze_shot::Keep { studio: true },
        )?;
        let picture = source.picture.clone().ok_or("picture")?;
        let media = source.media.clone().ok_or("media")?;
        assert!(!source.draft, "the raw shot is a real capture");
        assert!(
            !discard_draft(&source, &runtime_dir()),
            "closing the editor keeps the raw shot"
        );
        assert_eq!(fs::read(&picture)?, raw);

        let beside = commit_store(
            b"edit beside",
            &Source::draft(source.path.clone()),
            &folders,
            "20270304_050608",
            "shot-beside",
            None,
        )?;
        assert!(beside.fresh);
        assert_ne!(beside.picture, picture);
        assert_eq!(fs::read(&beside.picture)?, b"edit beside");
        assert_eq!(fs::read(&picture)?, raw, "Ctrl+Shift+S leaves the raw shot");

        let over = commit_store(
            b"edit over",
            &source,
            &folders,
            "20270304_050609",
            "shot-over",
            None,
        )?;
        assert!(!over.fresh);
        assert_eq!(over.picture, picture, "Ctrl+S saves over the raw shot");
        assert_eq!(over.media, media);
        assert_eq!(fs::read(&picture)?, b"edit over");
        assert_eq!(fs::read(&media)?, b"edit over");
        Ok(())
    }

    #[test]
    fn a_draft_reaches_history_only_on_commit_and_vanishes_on_close() -> Res {
        use std::os::unix::fs::PermissionsExt;
        let root = TempDir::new("draft")?;
        let folders = folders(&root.0)?;
        let drafts = root.0.join("runtime");
        let draft = provenance::write_draft(&drafts, "7", b"raw unredacted")?;
        assert_eq!(fs::metadata(&draft)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_dir(&folders.media)?.count(),
            0,
            "nothing in history"
        );
        assert_eq!(
            fs::read_dir(&folders.pictures)?.count(),
            0,
            "nothing in Pictures"
        );

        let source = Source::draft(draft.clone());
        let cancelled = Source::draft(provenance::write_draft(&drafts, "8", b"raw")?);
        assert!(
            discard_draft(&cancelled, &drafts),
            "Esc / × / Super+Q discard"
        );
        assert!(!cancelled.path.exists());
        assert!(
            !discard_draft(
                &Source {
                    draft: false,
                    ..source.clone()
                },
                &drafts
            ),
            "a committed capture is never deleted"
        );
        let stray = root.0.join("reaper-annotate-draft-x.png");
        fs::write(&stray, b"x")?;
        assert!(
            !discard_draft(&Source::draft(stray.clone()), &drafts),
            "only files inside the private draft folder"
        );
        assert!(stray.exists());

        let stored = commit_store(
            b"redacted",
            &source,
            &folders,
            "20270101_000011",
            "shot-11",
            None,
        )?;
        assert!(stored.fresh, "a draft is a new capture");
        assert_eq!(fs::read(&stored.media)?, b"redacted");
        assert_eq!(fs::read(&stored.picture)?, b"redacted");
        assert_eq!(
            fs::read(&draft)?,
            b"raw unredacted",
            "the draft itself isn't reused"
        );
        assert!(discard_draft(&source, &drafts));
        assert_eq!(fs::read_dir(&drafts)?.count(), 0);
        Ok(())
    }

    #[test]
    fn interrupted_redaction_rolls_forward_with_public_copy_already_redacted() -> Res {
        let root = TempDir::new("redaction-recovery")?;
        let folders = folders(&root.0)?;
        let picture = folders.pictures.join("Reaper_existing.png");
        let media = folders.media.join("shot-existing.png");
        fs::write(&picture, b"unredacted")?;
        fs::create_dir(&media)?;
        let source = Source {
            media: Some(media.clone()),
            picture: Some(picture.clone()),
            ..Source::default()
        };
        assert!(commit_store(
            b"redacted",
            &source,
            &folders,
            "unused",
            "shot-unused",
            None
        )
        .is_err());
        assert_eq!(fs::read(&picture)?, b"redacted");
        assert!(folders.media.join(JOURNAL).exists());
        fs::remove_dir(&media)?;
        recover_locked(&folders)?;
        assert_eq!(fs::read(media)?, b"redacted");
        assert!(!folders.media.join(JOURNAL).exists());
        Ok(())
    }

    #[test]
    fn exports_fold_in_a_pending_crop() {
        let snap = Snapshot::default();
        let view = Area::full(64, 48);
        let pending = Area {
            x: 10.0,
            y: 8.0,
            w: 20.0,
            h: 12.0,
        };
        assert_eq!(snap.with_pending(Some(pending), view).crop, Some(pending));
        assert_eq!(snap.with_pending(None, view), snap);
        let tiny = Area { w: 1.0, ..pending };
        assert_eq!(snap.with_pending(Some(tiny), view).crop, None);
        let spill = Area {
            x: 50.0,
            y: 40.0,
            w: 40.0,
            h: 40.0,
        };
        assert_eq!(
            snap.with_pending(Some(spill), view).crop,
            Some(Area {
                x: 50.0,
                y: 40.0,
                w: 14.0,
                h: 8.0
            })
        );
    }

    fn decode(png: &[u8]) -> std::result::Result<cairo::ImageSurface, cairo::IoError> {
        cairo::ImageSurface::create_from_png(&mut io::Cursor::new(png.to_vec()))
    }

    #[test]
    fn ocr_only_ever_sees_flattened_cropped_redacted_pixels() -> Res {
        let img = fixture();
        let blur = Area {
            x: 32.0,
            y: 0.0,
            w: 32.0,
            h: 48.0,
        };
        let snap = Snapshot {
            marks: vec![mark(
                Shape::Redact {
                    area: blur,
                    style: Redact::Pixelate,
                },
                SWATCHES[0].1,
            )],
            crop: None,
        }
        .with_pending(
            Some(Area {
                x: 28.0,
                y: 0.0,
                w: 36.0,
                h: 48.0,
            }),
            Area::full(64, 48),
        );
        let root = TempDir::new("ocr")?;
        let seen = RefCell::new(Vec::new());
        let (_, by_bridge) = ocr_with(
            &img,
            &snap,
            |png| {
                seen.borrow_mut().push(png.to_vec());
                Ok(Some("local".into()))
            },
            |_| Ok("bridge".into()),
            Some(&root.0),
        )?
        .ok_or("no recogniser")?;
        assert!(!by_bridge);
        let mut local = decode(&seen.borrow()[0])?;
        assert_eq!((local.width(), local.height()), (36, 48), "crop applied");
        assert_eq!(
            pixel(&mut local, 0, 0),
            0xffff_0000,
            "left of the redaction"
        );
        for x in 4..36 {
            let p = pixel(&mut local, x, 5);
            assert!(p != 0xff00_0000 && p != 0xffff_ffff, "({x},5) unredacted");
        }

        let handed = RefCell::new(None);
        let (text, by_bridge) = ocr_with(
            &img,
            &snap,
            |_| Ok(None),
            |path| {
                *handed.borrow_mut() = Some((path.to_path_buf(), fs::read(path)?));
                Ok("from bridge".into())
            },
            Some(&root.0),
        )?
        .ok_or("no recogniser")?;
        assert!(by_bridge && text == "from bridge");
        let (path, bytes) = handed.borrow_mut().take().ok_or("bridge not called")?;
        assert!(
            path.starts_with(&root.0),
            "a private copy, not the source file"
        );
        assert!(
            !path.exists(),
            "the copy is deleted after the bridge answers"
        );
        assert_eq!(
            bytes,
            seen.borrow()[0],
            "the bridge gets the same flattened pixels"
        );
        Ok(())
    }

    #[test]
    fn draft_ocr_never_writes_to_the_media_folder() -> Res {
        let img = fixture();
        let root = TempDir::new("ocr-draft")?;
        assert_eq!(ocr_scratch(true, &root.0), None);
        assert_eq!(ocr_scratch(false, &root.0), Some(root.0.as_path()));
        let called = Cell::new(false);
        let answer = ocr_with(
            &img,
            &Snapshot::default(),
            |_| Ok(None),
            |_| {
                called.set(true);
                Ok("bridge".into())
            },
            ocr_scratch(true, &root.0),
        )?;
        assert!(answer.is_none(), "no tesseract and no fallback for a draft");
        assert!(!called.get(), "the bridge never sees a draft");
        assert_eq!(fs::read_dir(&root.0)?.count(), 0, "nothing written");

        let staged = RefCell::new(None);
        let answer = ocr_with(
            &img,
            &Snapshot::default(),
            |_| Ok(None),
            |path| {
                *staged.borrow_mut() = Some(path.to_path_buf());
                Ok("bridge".into())
            },
            ocr_scratch(false, &root.0),
        )?;
        assert_eq!(answer, Some(("bridge".into(), true)));
        let staged = staged.borrow_mut().take().ok_or("bridge not called")?;
        assert!(
            staged.starts_with(&root.0),
            "a saved shot stages in the folder"
        );
        assert_eq!(fs::read_dir(&root.0)?.count(), 0, "and cleans it up");
        assert!(ocr_scratch_name(42, 3).starts_with(provenance::OCR_SCRATCH_PREFIX));
        Ok(())
    }

    #[test]
    fn commits_wait_for_the_decode_and_close_only_after_saving() -> Res {
        assert_eq!(commit_step(false, false, false), CommitStep::Queue);
        assert_eq!(commit_step(true, false, false), CommitStep::Run);
        assert_eq!(commit_step(false, true, false), CommitStep::Unreadable);
        assert_eq!(commit_step(true, false, true), CommitStep::Busy);
        assert_eq!(commit_step(false, false, true), CommitStep::Busy);
        assert_eq!(after_export(true, true), AfterExport::Close);
        assert_eq!(after_export(false, true), AfterExport::Reopen);
        assert_eq!(after_export(false, false), AfterExport::Report);

        let root = TempDir::new("commit-fail")?;
        let drafts = root.0.join("runtime");
        let draft = provenance::write_draft(&drafts, "9", b"raw")?;
        let blocked = root.0.join("not-a-folder");
        fs::write(&blocked, b"x")?;
        let folders = Folders {
            media: blocked.join("media"),
            pictures: root.0.join("pictures"),
            umask: 0o022,
        };
        let source = Source::draft(draft.clone());
        assert!(commit_store(
            b"png",
            &source,
            &folders,
            "20270101_000012",
            "shot-12",
            None
        )
        .is_err());
        assert!(draft.exists(), "a failed commit leaves the draft to retry");

        let media = root.0.join("media");
        let pictures = root.0.join("pictures");
        fs::create_dir_all(media.join("shot-13.links.json"))?;
        let folders = Folders {
            media: media.clone(),
            pictures: pictures.clone(),
            umask: 0o022,
        };
        let pngs = |dir: &Path| -> std::io::Result<usize> {
            Ok(fs::read_dir(dir)?
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
                .count())
        };
        for _ in 0..2 {
            assert!(
                commit_store(
                    b"png",
                    &source,
                    &folders,
                    "20270101_000013",
                    "shot-13",
                    None
                )
                .is_err(),
                "the sidecar can't be written"
            );
            assert_eq!(pngs(&media)?, 0, "the fresh media file is removed");
            assert_eq!(pngs(&pictures)?, 0, "the fresh picture is removed");
        }
        assert!(draft.exists());
        Ok(())
    }

    #[test]
    fn a_reopened_editor_floats_at_its_last_size() {
        assert_eq!(float_size((900, 600), (1200, 800)), (900, 600));
        assert_eq!(float_size((0, 0), (1200, 800)), (1200, 800));
    }

    #[test]
    fn step_stamps_count_up_and_paint_a_badge() -> Res {
        let mut snap = Snapshot::default();
        assert_eq!(snap.next_step(), 1);
        for n in 1..=3 {
            snap.marks.push(mark(
                Shape::Step {
                    at: (40.0 + 60.0 * f64::from(n), 60.0),
                    n,
                },
                SWATCHES[3].1,
            ));
        }
        assert_eq!(snap.next_step(), 4);
        snap.marks.remove(1);
        assert_eq!(
            snap.next_step(),
            4,
            "numbers never repeat after an undo of the middle"
        );
        let img = Image::from_surface(&cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            300,
            120,
        )?)?;
        let mut out = flatten(&img, &snap)?;
        let p = pixel(&mut out, 100 + 6, 60);
        assert_eq!(p >> 24, 0xff, "badge is opaque");
        assert!(
            ((p >> 8) & 0xff) > 0x60 && (p & 0xff) > 0xe0,
            "badge is the blue swatch"
        );
        let centre = pixel(&mut out, 100, 60);
        assert_ne!(centre, p, "a numeral is drawn in the middle");
        assert_eq!(pixel(&mut out, 5, 5) >> 24, 0, "nothing far away");
        assert_eq!(ink_on(SWATCHES[0].1), SPEC.ink.dark, "amber takes dark ink");
        assert_eq!(ink_on(SWATCHES[1].1), SPEC.ink.light, "red takes white ink");
        Ok(())
    }

    #[test]
    fn zoom_and_pan_stay_in_bounds() {
        assert_eq!(zoom_step(1.0, true), 1.5);
        assert_eq!(zoom_step(1.0, false), 0.75);
        assert_eq!(zoom_step(0.8, true), 1.0);
        assert_eq!(zoom_step(ZOOM_MAX, true), ZOOM_MAX);
        assert_eq!(zoom_step(ZOOM_MIN, false), ZOOM_MIN);
        assert_eq!((ZOOM_MIN, ZOOM_MAX), (0.25, 4.0));
        assert!((zoom_scroll(1.0, -1.0, true) - 1.18).abs() < 1e-9);
        assert!((zoom_scroll(1.0, 1.0, true) - 1.0 / 1.18).abs() < 1e-9);
        assert!((zoom_scroll(1.0, -10.0, false) - 0.12_f64.exp()).abs() < 1e-9);
        assert_eq!(zoom_scroll(4.0, -3.0, true), ZOOM_MAX);
        assert_eq!(zoom_scroll(0.3, 9.0, true), ZOOM_MIN);
        assert_eq!(
            zoom_scroll(0.2, 1.0, true),
            0.2,
            "a fit below 25 % never zooms in when zooming out"
        );
        assert_eq!(
            clamp_pan((50.0, 50.0), (400.0, 300.0), (800.0, 600.0)),
            (0.0, 0.0)
        );
        assert_eq!(
            clamp_pan((500.0, -500.0), (1000.0, 900.0), (800.0, 600.0)),
            (100.0, -150.0)
        );
        assert_eq!(
            clamp_pan((-20.0, 10.0), (1000.0, 900.0), (800.0, 600.0)),
            (-20.0, 10.0)
        );
    }

    #[test]
    fn every_label_font_draws_text() -> Res {
        for font in TextFont::ALL {
            let img = Image::from_surface(&cairo::ImageSurface::create(
                cairo::Format::ARgb32,
                260,
                80,
            )?)?;
            let snap = Snapshot {
                marks: vec![mark(
                    Shape::Text {
                        at: (10.0, 10.0),
                        text: "Ship it".into(),
                        font,
                        pill: false,
                    },
                    SWATCHES[4].1,
                )],
                crop: None,
            };
            let mut out = flatten(&img, &snap)?;
            let inked = (0..80)
                .flat_map(|y| (0..260).map(move |x| (x, y)))
                .filter(|&(x, y)| pixel(&mut out, x, y) >> 24 > 0)
                .count();
            assert!(inked > 200, "{font:?} drew {inked} px");
        }
        Ok(())
    }

    fn blank(w: i32, h: i32) -> std::result::Result<Image, Box<dyn std::error::Error>> {
        Ok(Image::from_surface(&cairo::ImageSurface::create(
            cairo::Format::ARgb32,
            w,
            h,
        )?)?)
    }

    fn label(at: (f64, f64), text: &str, font: TextFont, pill: bool) -> Shape {
        Shape::Text {
            at,
            text: text.into(),
            font,
            pill,
        }
    }

    fn board() -> Vec<Mark> {
        let red = SWATCHES[0].1;
        vec![
            mark(
                Shape::Arrow {
                    from: (20.0, 20.0),
                    to: (120.0, 20.0),
                },
                red,
            ),
            mark(label((170.0, 40.0), "hi", TextFont::Sans, true), red),
            mark(
                Shape::Rect(Area {
                    x: 150.0,
                    y: 20.0,
                    w: 100.0,
                    h: 60.0,
                }),
                red,
            ),
            mark(
                Shape::Ellipse(Area {
                    x: 20.0,
                    y: 100.0,
                    w: 100.0,
                    h: 60.0,
                }),
                red,
            ),
            mark(
                Shape::Step {
                    at: (200.0, 150.0),
                    n: 1,
                },
                red,
            ),
            mark(
                Shape::Pen(vec![(20.0, 200.0), (60.0, 220.0), (100.0, 200.0)]),
                red,
            ),
            mark(
                Shape::Redact {
                    area: Area {
                        x: 150.0,
                        y: 200.0,
                        w: 80.0,
                        h: 40.0,
                    },
                    style: Redact::Pixelate,
                },
                red,
            ),
            mark(
                Shape::Highlight(Area {
                    x: 300.0,
                    y: 200.0,
                    w: 60.0,
                    h: 30.0,
                }),
                red,
            ),
        ]
    }

    #[test]
    fn a_held_arrow_key_is_one_undo_step() {
        let mut h = History::default();
        for m in board() {
            h.push(m);
        }
        let redaction = 6;
        let original = h.current().marks[redaction].clone();
        let steps = h.undo.len();
        let t0 = Instant::now();
        for k in 0..10u64 {
            let at = t0 + Duration::from_millis(30 * k);
            assert!(h.nudge_at(redaction, 2.0, 0.0, at), "nudge {k}");
        }
        assert_eq!(h.undo.len(), steps + 1, "ten nudges, one undo step");
        let mut moved = original.clone();
        moved.shape.translate(20.0, 0.0);
        assert_eq!(h.current().marks[redaction], moved);

        assert!(h.undo());
        assert_eq!(
            h.current().marks[redaction],
            original,
            "undo restores the start"
        );
        assert_eq!(h.undo.len(), steps);
        assert!(h.redo());
        assert_eq!(h.current().marks[redaction], moved);

        let later = t0 + Duration::from_millis(270);
        assert!(h.nudge_at(redaction, 2.0, 0.0, later));
        assert_eq!(h.undo.len(), steps + 2, "a redo ends the burst");
        assert!(h.nudge_at(redaction, 2.0, 0.0, later + NUDGE_BURST));
        assert_eq!(
            h.undo.len(),
            steps + 2,
            "a gap of exactly the burst still joins"
        );
        let pause = later + NUDGE_BURST * 2 + Duration::from_millis(1);
        assert!(h.nudge_at(redaction, 2.0, 0.0, pause));
        assert_eq!(h.undo.len(), steps + 3, "a pause starts a new step");
        assert!(h.nudge_at(0, 0.0, 2.0, pause));
        assert_eq!(h.undo.len(), steps + 4, "another mark is its own step");
        assert!(h.restyle(0, Restyle::Size(Size::Large)));
        assert!(h.nudge_at(0, 0.0, 2.0, pause));
        assert_eq!(h.undo.len(), steps + 6, "any other edit ends the burst");
        assert!(!h.nudge_at(999, 1.0, 1.0, pause));
    }

    #[test]
    fn every_placed_mark_is_hit_on_its_ink_and_missed_beside_it() {
        let marks = board();
        let unit = unit_for(400, 300);
        let at = |p| hit_test(&marks, p, unit, 2.0);
        assert_eq!(at((70.0, 22.0)), Some(0), "arrow shaft");
        assert_eq!(at((70.0, 40.0)), None, "beside the arrow");
        assert_eq!(
            at((178.0, 50.0)),
            Some(1),
            "the label wins over the box around it"
        );
        assert_eq!(at((150.0, 70.0)), Some(2), "rect outline");
        assert_eq!(
            at((235.0, 70.0)),
            Some(2),
            "inside a hollow rect still picks it"
        );
        assert_eq!(at((300.0, 70.0)), None);
        assert_eq!(at((20.0, 130.0)), Some(3), "ellipse outline");
        assert_eq!(at((70.0, 130.0)), Some(3), "inside the ellipse");
        assert_eq!(at((5.0, 130.0)), None);
        assert_eq!(
            at((22.0, 103.0)),
            None,
            "the ellipse's box corner isn't the ellipse"
        );
        assert_eq!(at((205.0, 150.0)), Some(4), "step badge");
        assert_eq!(at((60.0, 221.0)), Some(5), "pen stroke");
        assert_eq!(at((60.0, 240.0)), None, "under the pen stroke");
        assert_eq!(at((190.0, 220.0)), Some(6), "redaction");
        assert_eq!(at((330.0, 215.0)), Some(7), "highlight");
        assert_eq!(at((390.0, 290.0)), None, "empty canvas");
        let labels = hit_test_by(&marks, (235.0, 70.0), unit, 2.0, |m| {
            Tool::Text.picks(&m.shape)
        });
        assert_eq!(labels, None, "the Text tool only picks labels");
        assert!(Tool::Select.picks(&marks[0].shape) && !Tool::Arrow.picks(&marks[1].shape));
    }

    #[test]
    fn moving_restyling_retexting_and_deleting_are_each_one_undo_step() {
        let mut h = History::default();
        for m in board() {
            h.push(m);
        }
        let unit = unit_for(400, 300);
        let step = hit_test(&h.current().marks, (205.0, 150.0), unit, 2.0).unwrap_or(99);
        let before = h.current().marks[step].clone();
        let mut moved = before.clone();
        moved.shape.translate(10.0, -5.0);
        assert!(h.replace(step, moved.clone()));
        assert_eq!(
            h.current().marks[step].shape,
            Shape::Step {
                at: (210.0, 145.0),
                n: 1
            }
        );
        assert!(
            !h.replace(step, moved.clone()),
            "an unmoved drop adds no step"
        );
        assert!(h.undo());
        assert_eq!(h.current().marks[step], before);
        assert!(h.redo());
        assert_eq!(h.current().marks[step], moved);

        assert!(h.nudge(step, 2.0, 0.0));
        assert!(matches!(
            h.current().marks[step].shape,
            Shape::Step {
                at: (212.0, 145.0),
                ..
            }
        ));

        let blue = SWATCHES[3].1;
        assert!(h.restyle(step, Restyle::Color(blue)));
        assert!(h.restyle(step, Restyle::Size(Size::Large)));
        assert_eq!(
            (h.current().marks[step].color, h.current().marks[step].size),
            (blue, Size::Large)
        );
        assert!(
            !h.restyle(6, Restyle::Color(blue)),
            "redactions have no ink"
        );
        assert!(h.restyle(6, Restyle::Redact(Redact::Solid)));
        assert!(matches!(
            h.current().marks[6].shape,
            Shape::Redact {
                style: Redact::Solid,
                ..
            }
        ));
        assert!(
            !h.restyle(0, Restyle::Font(TextFont::Mono)),
            "only labels have a face"
        );
        assert!(h.restyle(1, Restyle::Font(TextFont::Mono)));
        assert!(h.restyle(1, Restyle::Pill(false)));
        assert_eq!(
            h.current().marks[1].shape,
            label((170.0, 40.0), "hi", TextFont::Mono, false)
        );

        assert!(h.retext(1, "  hello\nworld \n"));
        assert!(
            matches!(&h.current().marks[1].shape, Shape::Text { text, .. } if text == "hello\nworld")
        );
        assert!(!h.retext(0, "not a label"), "arrows can't be retexted");
        let n = h.current().marks.len();
        assert!(h.retext(1, "   "), "emptying a label removes it");
        assert_eq!(h.current().marks.len(), n - 1);
        assert!(h.undo());
        assert_eq!(h.current().marks.len(), n);

        let arrow = h.current().marks[0].clone();
        assert!(h.remove(0));
        assert_eq!(h.current().marks.len(), n - 1);
        assert!(
            !h.current().marks.contains(&arrow),
            "only the selected mark goes"
        );
        assert!(h.undo());
        assert_eq!(h.current().marks[0], arrow);
        assert!(h.redo());
        assert_eq!(h.current().marks.len(), n - 1);
        assert!(!h.remove(999) && !h.nudge(999, 1.0, 1.0) && !h.replace(999, arrow));
    }

    #[test]
    fn shift_snaps_arrows_to_45_degrees_and_boxes_to_squares() -> Res {
        let close =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
        let len = 100.0_f64.hypot(8.0);
        assert!(close(
            constrain(Tool::Arrow, (0.0, 0.0), (100.0, 8.0)),
            (len, 0.0)
        ));
        let diag = constrain(Tool::Arrow, (0.0, 0.0), (50.0, 47.0));
        assert!((diag.0 - diag.1).abs() < 1e-6 && diag.0 > 0.0, "{diag:?}");
        assert!(close(
            constrain(Tool::Arrow, (10.0, 10.0), (7.0, -70.0)),
            (10.0, 10.0 - 3.0_f64.hypot(80.0))
        ));
        assert_eq!(
            constrain(Tool::Rect, (10.0, 10.0), (40.0, 20.0)),
            (40.0, 40.0)
        );
        assert_eq!(
            constrain(Tool::Rect, (10.0, 10.0), (-20.0, 15.0)),
            (-20.0, 40.0)
        );
        assert_eq!(
            constrain(Tool::Ellipse, (0.0, 0.0), (-12.0, -30.0)),
            (-30.0, -30.0)
        );
        assert_eq!(
            constrain(Tool::Highlight, (0.0, 0.0), (5.0, 9.0)),
            (5.0, 9.0)
        );
        let b = constrain(Tool::Ellipse, (0.0, 0.0), (60.0, 25.0));
        let Some(Shape::Ellipse(circle)) =
            Shape::dragged(Tool::Ellipse, (0.0, 0.0), b, Redact::default())
        else {
            return Err("an ellipse drags out an ellipse".into());
        };
        assert_eq!((circle.w, circle.h), (60.0, 60.0), "a perfect circle");
        Ok(())
    }

    #[test]
    fn handles_reshape_around_the_opposite_corner() {
        let a = Area {
            x: 10.0,
            y: 10.0,
            w: 40.0,
            h: 20.0,
        };
        let rect = Shape::Rect(a);
        let grow = rect.reshaped(Handle::Corner(3), (80.0, 50.0), false);
        assert_eq!(grow, Shape::Rect(Area::between((10.0, 10.0), (80.0, 50.0))));
        let pull = rect.reshaped(Handle::Corner(0), (0.0, 0.0), false);
        assert_eq!(pull, Shape::Rect(Area::between((0.0, 0.0), (50.0, 30.0))));
        let square = rect.reshaped(Handle::Corner(3), (80.0, 20.0), true);
        assert_eq!(
            square,
            Shape::Rect(Area::between((10.0, 10.0), (80.0, 80.0)))
        );
        let arrow = Shape::Arrow {
            from: (0.0, 0.0),
            to: (10.0, 0.0),
        };
        assert_eq!(
            arrow.reshaped(Handle::To, (40.0, 3.0), true),
            Shape::Arrow {
                from: (0.0, 0.0),
                to: (40.0_f64.hypot(3.0), 0.0)
            }
        );
        let pen = Shape::Pen(vec![(0.0, 0.0), (10.0, 5.0), (10.0, 10.0)]);
        assert_eq!(
            pen.reshaped(Handle::Corner(3), (20.0, 30.0), false),
            Shape::Pen(vec![(0.0, 0.0), (20.0, 15.0), (20.0, 30.0)])
        );
        let red = SWATCHES[0].1;
        assert_eq!(mark(rect, red).handles().len(), 4);
        assert_eq!(
            mark(arrow, red).handles(),
            vec![(Handle::From, (0.0, 0.0)), (Handle::To, (10.0, 0.0))]
        );
        assert!(mark(label((0.0, 0.0), "x", TextFont::Sans, true), red)
            .handles()
            .is_empty());
        assert!(mark(
            Shape::Step {
                at: (0.0, 0.0),
                n: 1
            },
            red
        )
        .handles()
        .is_empty());
    }

    /// The studio's numbers for the same marks on the same pictures
    /// (`tests/fixtures/mark-agreement.json`, generated from `src/editor/annotations.ts`).
    /// Quick Annotate loads the studio's own marks and must land within 0.01 px of every one.
    #[test]
    fn cairo_agrees_with_the_studio_on_every_mark() {
        use serde_json::Value;
        let table: Value =
            serde_json::from_str(include_str!("../../../tests/fixtures/mark-agreement.json"))
                .expect("agreement table parses");
        let num = |v: &Value| v.as_f64().expect("a number");
        let close = |what: &str, got: f64, want: &Value| {
            let want = num(want);
            assert!(
                (got - want).abs() <= 0.01,
                "{what}: cairo {got}, studio {want}"
            );
        };
        let item = |key: &str| -> AnnotationItem {
            serde_json::from_value(table["marks"][key].clone()).expect("a studio mark")
        };
        let cases = table["cases"].as_array().expect("cases");
        assert_eq!(cases.len(), 4);
        for case in cases {
            let (w, h) = (
                case["size"][0].as_i64().expect("width") as i32,
                case["size"][1].as_i64().expect("height") as i32,
            );
            let at = |what: &str| format!("{w}×{h} {what}");
            let unit = unit_for(w, h);
            close(&at("unit"), unit, &case["unit"]);
            for (size, key) in [
                (Size::Small, "thin"),
                (Size::Medium, "regular"),
                (Size::Large, "bold"),
            ] {
                close(&at(key), size.stroke() * unit, &case["stroke"][key]);
            }
            close(&at("shadow"), SPEC.shadow.dy * unit, &case["shadowDy"]);
            for key in ["arrow", "shortArrow"] {
                let mark = load_mark(&item(key), (w, h)).expect("an arrow");
                let (from, to) = match mark.shape {
                    Shape::Arrow { from, to } => Some((from, to)),
                    _ => None,
                }
                .expect("an arrow loads as an arrow");
                let outline = arrow_outline(from, to, mark.size.stroke() * unit);
                assert!(outline.is_some(), "{} keeps its head", at(key));
                let outline = outline.unwrap_or_default();
                for (i, (p, want)) in outline
                    .iter()
                    .zip(case[key].as_array().expect("points"))
                    .enumerate()
                {
                    close(&at(&format!("{key}[{i}].x")), p.0, &want[0]);
                    close(&at(&format!("{key}[{i}].y")), p.1, &want[1]);
                }
            }
            let mark = load_mark(&item("rect"), (w, h)).expect("a rect");
            let r = match mark.shape {
                Shape::Rect(r) => Some(r),
                _ => None,
            }
            .expect("a rect loads as a rect");
            let want = &case["rect"];
            close(&at("rect.x"), r.x, &want["x"]);
            close(&at("rect.y"), r.y, &want["y"]);
            close(&at("rect.w"), r.w, &want["w"]);
            close(&at("rect.h"), r.h, &want["h"]);
            let corner = |radius: f64| radius.min(r.w * 0.5).min(r.h * 0.5);
            close(
                &at("rect radius"),
                corner(SPEC.rect.radius * unit),
                &want["radius"],
            );
            close(
                &at("highlight"),
                SPEC.highlight.radius * unit,
                &case["highlightRadius"],
            );
            close(
                &at("spotlight"),
                SPEC.spotlight.radius * unit,
                &case["spotlightRadius"],
            );
            close(
                &at("redact radius"),
                SPEC.redact.radius * unit,
                &case["redactRadius"],
            );
            let (shape, radius) = redaction_shape(r, SPEC.redact.radius * unit);
            let want = &case["redactShape"];
            close(&at("redact.x"), shape.x, &want["x"]);
            close(&at("redact.y"), shape.y, &want["y"]);
            close(&at("redact.w"), shape.w, &want["w"]);
            close(&at("redact.h"), shape.h, &want["h"]);
            close(&at("redact.r"), radius, &want["r"]);
            let anchor = (r.x, r.y);
            for (size, key) in [
                (Size::Small, "thin"),
                (Size::Medium, "regular"),
                (Size::Large, "bold"),
            ] {
                let want = &case["sizes"][key];
                let at = |what: &str| at(&format!("{key} {what}"));
                close(
                    &at("step radius"),
                    step_radius(size, unit),
                    &want["stepRadius"],
                );
                close(&at("step px"), step_px(size, 7, unit), &want["stepFontPx"]);
                close(
                    &at("step px long"),
                    step_px(size, 128, unit),
                    &want["stepFontPxLong"],
                );
                close(&at("text px"), text_px(size, unit), &want["textFontPx"]);
                let one = text_box(anchor, &[10.0], size, unit);
                let two = text_box(anchor, &[10.0, 20.0], size, unit);
                close(&at("text pad x"), one.pad_x, &want["textPadX"]);
                close(&at("text pad y"), one.pad_y, &want["textPadY"]);
                close(&at("text line"), one.line_h, &want["textLineHeight"]);
                close(&at("text radius"), one.r, &want["textRadius"]);
                close(&at("text top"), one.y, &want["textTop"]);
                close(&at("text height"), one.h, &want["textHeight"]);
                close(&at("two-line top"), two.y, &want["textTwoLineTop"]);
                close(&at("two-line height"), two.h, &want["textTwoLineHeight"]);
                assert_eq!(Size::from_stroke_width(size.stroke_width()), size);
            }
            let cells = redaction_cell_sizes(w, h);
            for (got, key) in cells.iter().zip(["pixelate", "blurCoarse", "blurFine"]) {
                let want = &case["redactCells"][key];
                assert_eq!(
                    (i64::from(got.0), i64::from(got.1)),
                    (
                        want[0].as_i64().unwrap_or(-1),
                        want[1].as_i64().unwrap_or(-1)
                    ),
                    "{}",
                    at(key)
                );
            }
        }
    }

    #[test]
    fn the_swatches_are_the_studios() {
        assert_eq!(SWATCHES.len(), SPEC.colors.len());
        for ((label, colour), spec) in SWATCHES.iter().zip(&SPEC.colors) {
            assert_eq!(*label, spec.label);
            assert_eq!(*colour, spec.value, "{label}");
        }
    }

    #[test]
    fn every_redaction_style_destroys_inside_and_spares_outside() -> Res {
        let img = fixture();
        let area = Area {
            x: 32.0,
            y: 0.0,
            w: 32.0,
            h: 48.0,
        };
        for style in Redact::ALL {
            let snap = Snapshot {
                marks: vec![mark(Shape::Redact { area, style }, SWATCHES[0].1)],
                crop: None,
            };
            let mut out = flatten(&img, &snap)?;
            for y in 0..48 {
                for x in 32..64 {
                    let p = pixel(&mut out, x, y);
                    let original = pixel_of(&img, x, y);
                    match style {
                        Redact::Solid => assert_eq!(p, 0xff00_0000, "{style:?} ({x},{y})"),
                        _ => {
                            assert_ne!(p, original, "{style:?} ({x},{y}) survived");
                            assert!(p != 0xff00_0000 && p != 0xffff_ffff, "{style:?} ({x},{y})");
                        }
                    }
                }
            }
            let (shape, _) = redaction_shape(area, SPEC.redact.radius * unit_for(64, 48));
            let outside = (28_u32..32)
                .rev()
                .find(|&x| f64::from(x) + 1.0 <= shape.x)
                .map(|x| usize::try_from(x).unwrap_or(0))
                .expect("the corner cover stays within a few pixels");
            for y in [0, 20, 47] {
                assert_eq!(
                    pixel(&mut out, outside, y),
                    0xffff_0000,
                    "{style:?} outside stays"
                );
            }
            if style == Redact::Blur {
                for x in 33..63 {
                    let (a, b) = (pixel(&mut out, x, 24), pixel(&mut out, x + 1, 24));
                    let step =
                        (0..4).map(|k| ((a >> (8 * k)) & 0xff).abs_diff((b >> (8 * k)) & 0xff));
                    assert!(step.max().unwrap_or(0) <= 12, "blur is smooth at {x}");
                }
            }
        }
        assert_eq!(img.data, fixture().data, "source pixels aren't modified");
        Ok(())
    }

    fn pixel_of(img: &Image, x: usize, y: usize) -> u32 {
        let i = y * img.stride + x * 4;
        img.data
            .get(i..i + 4)
            .and_then(|p| p.try_into().ok())
            .map_or(0, u32::from_ne_bytes)
    }

    fn inked(out: &mut cairo::ImageSurface) -> Option<Area> {
        let (w, h) = (out.width() as usize, out.height() as usize);
        let points: Vec<(f64, f64)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(out, x, y) >> 24 > 40)
            .map(|(x, y)| (x as f64, y as f64))
            .collect();
        Area::bbox(&points)
    }

    #[test]
    fn the_label_faces_are_distinct_pango_stacks_and_measure_exactly() -> Res {
        let widths: Vec<f64> = TextFont::ALL
            .iter()
            .map(|f| measure_text("Ship it 42", *f, 26.0).0)
            .collect();
        for (i, a) in widths.iter().enumerate() {
            for b in &widths[i + 1..] {
                assert!((a - b).abs() > 0.5, "faces look alike: {widths:?}");
            }
        }
        assert!(TextFont::Display.weight() > TextFont::Sans.weight());
        assert!(TextFont::Mono.family().contains("monospace"));
        assert!(TextFont::Sans.primary().starts_with("Geist"));
        let one = measure_text("Ag", TextFont::Sans, 26.0).1;
        let two = measure_text("Ag\nAg", TextFont::Sans, 26.0).1;
        assert!(two > one * 1.8, "Shift+Enter lines stack: {one} vs {two}");

        let unit = unit_for(320, 140);
        for font in TextFont::ALL {
            for pill in [false, true] {
                let img = blank(320, 140)?;
                let shape = label((40.0, 30.0), "Ship it", font, pill);
                let m = mark(shape, SWATCHES[3].1);
                let snap = Snapshot {
                    marks: vec![m.clone()],
                    crop: None,
                };
                let mut out = flatten(&img, &snap)?;
                let ink = inked(&mut out).ok_or("nothing drawn")?;
                let b = m.bounds(unit);
                let slack = text_px(m.size, unit) * 0.35;
                assert!(
                    ink.x >= b.x - slack
                        && ink.y >= b.y - slack
                        && ink.x + ink.w <= b.x + b.w + slack
                        && ink.y + ink.h <= b.y + b.h + slack,
                    "{font:?} pill={pill}: ink {ink:?} escapes {b:?}"
                );
                assert!(b.contains((ink.x + ink.w * 0.5, ink.y + ink.h * 0.5), 0.0));
                let lead = 40.0 + 2.0;
                let corner = pixel(&mut out, lead as usize, (b.y + b.h * 0.5) as usize);
                if pill {
                    assert_eq!(corner >> 24, 0xff, "{font:?}: the pill is opaque");
                    assert!(
                        corner & 0xff > 0xe0,
                        "{font:?}: the pill is the swatch blue"
                    );
                } else {
                    assert!(
                        corner >> 24 < 0x40,
                        "{font:?}: no backdrop without the pill"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn ellipses_and_pen_strokes_paint_where_drawn() -> Res {
        let blue = SWATCHES[3].1;
        let snap = Snapshot {
            marks: vec![
                mark(
                    Shape::Ellipse(Area {
                        x: 100.0,
                        y: 50.0,
                        w: 200.0,
                        h: 100.0,
                    }),
                    blue,
                ),
                mark(
                    Shape::Pen(vec![
                        (50.0, 250.0),
                        (150.0, 240.0),
                        (250.0, 260.0),
                        (350.0, 250.0),
                    ]),
                    blue,
                ),
            ],
            crop: None,
        };
        let mut out = flatten(&blank(400, 300)?, &snap)?;
        assert_eq!(pixel(&mut out, 100, 100) >> 24, 0xff, "ellipse left edge");
        assert_eq!(pixel(&mut out, 200, 50) >> 24, 0xff, "ellipse top edge");
        assert_eq!(pixel(&mut out, 200, 100) >> 24, 0, "ellipse is hollow");
        assert_eq!(
            pixel(&mut out, 102, 52) >> 24,
            0,
            "the box corner stays clear"
        );
        assert_eq!(pixel(&mut out, 50, 250) >> 24, 0xff, "pen start");
        assert_eq!(pixel(&mut out, 350, 250) >> 24, 0xff, "pen end");
        assert_eq!(pixel(&mut out, 200, 200) >> 24, 0, "nothing off the stroke");
        Ok(())
    }

    #[test]
    fn shape_tools_auto_select_while_freehand_and_step_stay_active() {
        for tool in [
            Tool::Arrow,
            Tool::Line,
            Tool::Rect,
            Tool::Ellipse,
            Tool::Highlight,
            Tool::Spotlight,
            Tool::Redact,
        ] {
            assert!(
                tool.auto_selects(),
                "{tool:?} should auto-select after draw"
            );
        }
        for tool in [
            Tool::Select,
            Tool::Pen,
            Tool::Marker,
            Tool::Text,
            Tool::Step,
            Tool::Image,
            Tool::Crop,
        ] {
            assert!(
                !tool.auto_selects(),
                "{tool:?} should stay active when unlocked"
            );
        }
        assert_eq!(Size::Large.prev(), Size::Medium);
        assert_eq!(Size::Medium.prev(), Size::Small);
        assert_eq!(Size::Small.prev(), Size::Small);
        assert_eq!(Size::Small.step_up(), Size::Medium);
        assert_eq!(Size::Medium.step_up(), Size::Large);
        assert_eq!(Size::Large.step_up(), Size::Large);
    }
}
