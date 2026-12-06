use crate::glass::{rounded_rect, Rgba};
use gtk4::prelude::*;
use gtk4::{cairo, DrawingArea};
use std::cell::Cell;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

/// Icons are drawn on an 18×18 logical grid with 1.5px round strokes.
pub const ICON_SIZE: i32 = 18;
const GRID: f64 = 18.0;
const STROKE: f64 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    GripDots,
    SourceArea,
    SourceWindow,
    SourceMonitor,
    Mic,
    MicOff,
    CursorZoom,
    Camera,
    CameraOff,
    PinsTray,
    Screenshot,
    Pause,
    Play,
    Stop,
    Close,
    Annotate,
    Copy,
    Text,
    Collapse,
    Expand,
    Arrow,
    Rect,
    Highlight,
    Blur,
    Crop,
    Undo,
    Redo,
    Pin,
    Save,
    Maximize,
    Restore,
    Step,
    Pointer,
    Ellipse,
    Pen,
    TextPill,
    Spotlight,
    Line,
    Marker,
    Image,
    Lock,
    Unlock,
    ScrollDown,
    ScrollUp,
    Check,
}

#[cfg(test)]
impl Icon {
    pub const ALL: [Icon; 45] = [
        Icon::GripDots,
        Icon::SourceArea,
        Icon::SourceWindow,
        Icon::SourceMonitor,
        Icon::Mic,
        Icon::MicOff,
        Icon::CursorZoom,
        Icon::Camera,
        Icon::CameraOff,
        Icon::PinsTray,
        Icon::Screenshot,
        Icon::Pause,
        Icon::Play,
        Icon::Stop,
        Icon::Close,
        Icon::Annotate,
        Icon::Copy,
        Icon::Text,
        Icon::Collapse,
        Icon::Expand,
        Icon::Arrow,
        Icon::Rect,
        Icon::Highlight,
        Icon::Blur,
        Icon::Crop,
        Icon::Undo,
        Icon::Redo,
        Icon::Pin,
        Icon::Save,
        Icon::Maximize,
        Icon::Restore,
        Icon::Step,
        Icon::Pointer,
        Icon::Ellipse,
        Icon::Pen,
        Icon::TextPill,
        Icon::Spotlight,
        Icon::Line,
        Icon::Marker,
        Icon::Image,
        Icon::Lock,
        Icon::Unlock,
        Icon::ScrollDown,
        Icon::ScrollUp,
        Icon::Check,
    ];
}

fn line(cr: &cairo::Context, x0: f64, y0: f64, x1: f64, y1: f64) {
    let half_pixel = |coord: f64| (coord * 2.0).round() / 2.0;
    cr.move_to(half_pixel(x0), half_pixel(y0));
    cr.line_to(half_pixel(x1), half_pixel(y1));
}

fn dot(cr: &cairo::Context, x: f64, y: f64, r: f64) -> Result<(), cairo::Error> {
    cr.new_sub_path();
    cr.arc(x, y, r, 0.0, TAU);
    cr.fill()
}

/// Cuts a transparent channel along the slash so it reads cleanly over the glyph, then
/// draws the slash a touch heavier than the glyph so "off" is legible at a glance.
fn slash(cr: &cairo::Context, color: Rgba) -> Result<(), cairo::Error> {
    cr.save()?;
    cr.set_operator(cairo::Operator::Clear);
    cr.set_line_width(STROKE + 2.4);
    line(cr, 2.75, 2.25, 15.75, 15.25);
    cr.stroke()?;
    cr.restore()?;
    color.set(cr);
    cr.save()?;
    cr.set_line_width(STROKE + 0.35);
    line(cr, 2.75, 2.25, 15.75, 15.25);
    cr.stroke()?;
    cr.restore()
}

fn mic(cr: &cairo::Context) -> Result<(), cairo::Error> {
    rounded_rect(cr, 6.75, 2.25, 4.5, 8.5, 2.25);
    cr.stroke()?;
    cr.new_sub_path();
    cr.arc_negative(9.0, 8.0, 4.5, PI, 0.0);
    cr.stroke()?;
    line(cr, 9.0, 12.5, 9.0, 15.5);
    line(cr, 6.5, 15.5, 11.5, 15.5);
    cr.stroke()
}

fn camera(cr: &cairo::Context) -> Result<(), cairo::Error> {
    rounded_rect(cr, 2.25, 5.0, 9.75, 8.0, 2.25);
    cr.stroke()?;
    cr.move_to(12.0, 8.0);
    cr.line_to(15.75, 5.9);
    cr.line_to(15.75, 12.1);
    cr.line_to(12.0, 10.0);
    cr.close_path();
    cr.stroke()
}

fn chevron(cr: &cairo::Context, dir: f64) -> Result<(), cairo::Error> {
    cr.set_line_width(STROKE + 0.25);
    cr.move_to(9.0 - 2.25 * dir, 4.25);
    cr.line_to(9.0 + 2.5 * dir, 9.0);
    cr.line_to(9.0 - 2.25 * dir, 13.75);
    cr.stroke()?;
    cr.set_line_width(STROKE);
    Ok(())
}

/// A rounded return arrow; `dir` 1.0 points left (undo), -1.0 right (redo).
fn turn(cr: &cairo::Context, dir: f64) -> Result<(), cairo::Error> {
    let x = |v: f64| 9.0 + (v - 9.0) * dir;
    cr.move_to(x(4.0), 7.0);
    cr.line_to(x(11.25), 7.0);
    cr.curve_to(x(13.9), 7.0, x(15.5), 8.9, x(15.5), 11.0);
    cr.curve_to(x(15.5), 13.1, x(13.9), 15.0, x(11.25), 15.0);
    cr.line_to(x(8.0), 15.0);
    cr.stroke()?;
    cr.move_to(x(7.0), 3.75);
    cr.line_to(x(3.75), 7.0);
    cr.line_to(x(7.0), 10.25);
    cr.stroke()
}

fn draw_glyph(cr: &cairo::Context, icon: Icon, color: Rgba) -> Result<(), cairo::Error> {
    color.set(cr);
    cr.set_line_width(STROKE);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    match icon {
        Icon::GripDots => {
            for x in [6.75, 11.25] {
                for y in [4.5, 9.0, 13.5] {
                    dot(cr, x, y, 1.2)?;
                }
            }
        }
        Icon::SourceArea => {
            let (a, b, r) = (2.75, 15.25, 3.0);
            for (cx, cy, start) in [
                (a + r, a + r, PI),
                (b - r, a + r, -FRAC_PI_2),
                (b - r, b - r, 0.0),
                (a + r, b - r, FRAC_PI_2),
            ] {
                cr.new_sub_path();
                cr.arc(cx, cy, r, start, start + FRAC_PI_2);
            }
            cr.stroke()?;
            let (m0, m1) = (7.9, 10.1);
            line(cr, m0, a, m1, a);
            line(cr, m0, b, m1, b);
            line(cr, a, m0, a, m1);
            line(cr, b, m0, b, m1);
            cr.stroke()?;
        }
        Icon::SourceWindow => {
            rounded_rect(cr, 2.25, 3.25, 13.5, 11.5, 2.5);
            cr.stroke()?;
            line(cr, 2.25, 7.0, 15.75, 7.0);
            cr.stroke()?;
            dot(cr, 4.6, 5.15, 0.7)?;
            dot(cr, 6.6, 5.15, 0.7)?;
        }
        Icon::SourceMonitor => {
            rounded_rect(cr, 2.25, 3.0, 13.5, 9.5, 2.0);
            cr.stroke()?;
            line(cr, 9.0, 12.5, 9.0, 15.0);
            line(cr, 6.0, 15.25, 12.0, 15.25);
            cr.stroke()?;
        }
        Icon::Mic => mic(cr)?,
        Icon::MicOff => {
            mic(cr)?;
            slash(cr, color)?;
        }
        Icon::CursorZoom => {
            cr.move_to(7.0, 7.0);
            cr.line_to(15.0, 9.9);
            cr.line_to(11.4, 11.4);
            cr.line_to(9.9, 15.0);
            cr.close_path();
            cr.stroke()?;
            line(cr, 4.6, 1.9, 4.6, 3.6);
            line(cr, 1.9, 4.6, 3.6, 4.6);
            line(cr, 2.4, 2.4, 3.4, 3.4);
            line(cr, 7.6, 2.6, 6.8, 3.9);
            line(cr, 2.6, 7.6, 3.9, 6.8);
            cr.stroke()?;
        }
        Icon::Camera => camera(cr)?,
        Icon::CameraOff => {
            camera(cr)?;
            slash(cr, color)?;
        }
        Icon::PinsTray => {
            cr.new_sub_path();
            cr.arc(7.75, 4.0, 2.0, PI, 3.0 * FRAC_PI_2);
            cr.line_to(13.5, 2.0);
            cr.arc(13.5, 4.0, 2.0, -FRAC_PI_2, 0.0);
            cr.line_to(15.5, 11.75);
            cr.stroke()?;
            rounded_rect(cr, 2.25, 6.25, 9.75, 9.5, 2.25);
            cr.stroke()?;
        }
        Icon::Screenshot => {
            cr.new_sub_path();
            cr.arc(9.0, 9.0, 6.75, 0.0, TAU);
            cr.stroke()?;
            for k in 0..6 {
                let a = f64::from(k) * PI / 3.0 - FRAC_PI_2;
                let (sx, sy) = (9.0 + 6.75 * a.cos(), 9.0 + 6.75 * a.sin());
                let b = a + 2.0 * PI / 3.0 + 0.32;
                let (ex, ey) = (9.0 + 2.9 * b.cos(), 9.0 + 2.9 * b.sin());
                line(cr, sx, sy, ex, ey);
            }
            cr.stroke()?;
        }
        Icon::Pause => {
            rounded_rect(cr, 5.0, 3.75, 2.75, 10.5, 1.1);
            rounded_rect(cr, 10.25, 3.75, 2.75, 10.5, 1.1);
            cr.fill()?;
        }
        Icon::Play => {
            cr.move_to(6.0, 4.0);
            cr.line_to(14.0, 9.0);
            cr.line_to(6.0, 14.0);
            cr.close_path();
            cr.fill_preserve()?;
            cr.stroke()?;
        }
        Icon::Stop => {
            rounded_rect(cr, 4.75, 4.75, 8.5, 8.5, 2.0);
            cr.fill()?;
        }
        Icon::Close => {
            line(cr, 5.25, 5.25, 12.75, 12.75);
            line(cr, 12.75, 5.25, 5.25, 12.75);
            cr.stroke()?;
        }
        Icon::Annotate => {
            cr.move_to(3.25, 14.75);
            cr.line_to(3.75, 11.75);
            cr.line_to(11.75, 3.75);
            cr.line_to(14.25, 6.25);
            cr.line_to(6.25, 14.25);
            cr.close_path();
            cr.stroke()?;
            line(cr, 10.0, 5.5, 12.5, 8.0);
            cr.stroke()?;
        }
        Icon::Copy => {
            rounded_rect(cr, 6.0, 6.0, 9.25, 9.25, 2.0);
            cr.stroke()?;
            cr.move_to(3.0, 11.0);
            cr.line_to(3.0, 4.75);
            cr.arc(4.75, 4.75, 1.75, PI, 3.0 * FRAC_PI_2);
            cr.line_to(11.0, 3.0);
            cr.stroke()?;
        }
        Icon::Text => {
            line(cr, 3.5, 4.0, 14.5, 4.0);
            line(cr, 9.0, 4.0, 9.0, 14.5);
            line(cr, 7.0, 14.5, 11.0, 14.5);
            cr.stroke()?;
        }
        Icon::Collapse => chevron(cr, -1.0)?,
        Icon::Expand => chevron(cr, 1.0)?,
        Icon::Arrow => {
            line(cr, 3.5, 14.5, 13.0, 5.0);
            cr.stroke()?;
            cr.move_to(7.5, 3.75);
            cr.line_to(14.25, 3.75);
            cr.line_to(14.25, 10.5);
            cr.stroke()?;
        }
        Icon::Rect => {
            rounded_rect(cr, 2.75, 3.75, 12.5, 10.5, 2.75);
            cr.stroke()?;
        }
        Icon::Highlight => {
            cr.move_to(4.0, 12.0);
            cr.line_to(10.75, 3.25);
            cr.line_to(14.25, 6.0);
            cr.line_to(7.5, 14.75);
            cr.close_path();
            cr.stroke()?;
            line(cr, 2.5, 15.75, 6.0, 15.75);
            cr.stroke()?;
            line(cr, 9.25, 5.25, 12.75, 8.0);
            cr.stroke()?;
        }
        Icon::Blur => {
            rounded_rect(cr, 2.5, 2.5, 13.0, 13.0, 2.75);
            cr.stroke()?;
            for (bx, by) in [
                (4.5, 4.5),
                (9.0, 4.5),
                (6.75, 9.0),
                (11.25, 9.0),
                (4.5, 11.25),
            ] {
                rounded_rect(cr, bx, by, 2.5, 2.5, 0.5);
            }
            cr.fill()?;
        }
        Icon::Crop => {
            cr.move_to(5.0, 1.75);
            cr.line_to(5.0, 13.0);
            cr.line_to(16.25, 13.0);
            cr.stroke()?;
            cr.move_to(1.75, 5.0);
            cr.line_to(13.0, 5.0);
            cr.line_to(13.0, 16.25);
            cr.stroke()?;
        }
        Icon::Undo => turn(cr, 1.0)?,
        Icon::Redo => turn(cr, -1.0)?,
        Icon::Pin => {
            cr.move_to(6.5, 2.75);
            cr.line_to(11.5, 2.75);
            cr.line_to(10.75, 4.0);
            cr.line_to(10.75, 7.75);
            cr.line_to(13.25, 10.75);
            cr.line_to(4.75, 10.75);
            cr.line_to(7.25, 7.75);
            cr.line_to(7.25, 4.0);
            cr.close_path();
            cr.stroke()?;
            line(cr, 9.0, 10.75, 9.0, 15.75);
            cr.stroke()?;
        }
        Icon::Save => {
            line(cr, 9.0, 2.75, 9.0, 11.0);
            cr.stroke()?;
            cr.move_to(5.5, 7.75);
            cr.line_to(9.0, 11.25);
            cr.line_to(12.5, 7.75);
            cr.stroke()?;
            cr.move_to(3.0, 11.75);
            cr.line_to(3.0, 13.25);
            cr.arc_negative(5.0, 13.25, 2.0, PI, FRAC_PI_2);
            cr.line_to(13.0, 15.25);
            cr.arc_negative(13.0, 13.25, 2.0, FRAC_PI_2, 0.0);
            cr.line_to(15.0, 11.75);
            cr.stroke()?;
        }
        Icon::Maximize => {
            for (a, b, c, d0, d1) in [
                (
                    (10.5, 3.0),
                    (15.0, 3.0),
                    (15.0, 7.5),
                    (15.0, 3.0),
                    (10.75, 7.25),
                ),
                (
                    (3.0, 10.5),
                    (3.0, 15.0),
                    (7.5, 15.0),
                    (3.0, 15.0),
                    (7.25, 10.75),
                ),
            ] {
                cr.move_to(a.0, a.1);
                cr.line_to(b.0, b.1);
                cr.line_to(c.0, c.1);
                line(cr, d0.0, d0.1, d1.0, d1.1);
            }
            cr.stroke()?;
        }
        Icon::Restore => {
            for (a, b, c, d0, d1) in [
                (
                    (10.75, 3.25),
                    (10.75, 7.25),
                    (14.75, 7.25),
                    (10.75, 7.25),
                    (15.0, 3.0),
                ),
                (
                    (3.25, 10.75),
                    (7.25, 10.75),
                    (7.25, 14.75),
                    (7.25, 10.75),
                    (3.0, 15.0),
                ),
            ] {
                cr.move_to(a.0, a.1);
                cr.line_to(b.0, b.1);
                cr.line_to(c.0, c.1);
                line(cr, d0.0, d0.1, d1.0, d1.1);
            }
            cr.stroke()?;
        }
        Icon::Step => {
            cr.new_sub_path();
            cr.arc(9.0, 9.0, 6.75, 0.0, TAU);
            cr.stroke()?;
            cr.move_to(7.6, 6.6);
            cr.line_to(9.4, 5.4);
            cr.line_to(9.4, 12.75);
            cr.stroke()?;
        }
        Icon::Pointer => {
            cr.move_to(4.75, 2.5);
            cr.line_to(4.75, 14.25);
            cr.line_to(7.9, 11.4);
            cr.line_to(10.1, 15.75);
            cr.line_to(12.0, 14.85);
            cr.line_to(9.85, 10.6);
            cr.line_to(14.0, 10.35);
            cr.close_path();
            cr.stroke()?;
        }
        Icon::Spotlight => {
            for (x, y, sx, sy) in [
                (2.5, 2.5, 1.0, 1.0),
                (15.5, 2.5, -1.0, 1.0),
                (2.5, 15.5, 1.0, -1.0),
                (15.5, 15.5, -1.0, -1.0),
            ] {
                cr.move_to(x, y + 3.5 * sy);
                cr.line_to(x, y);
                cr.line_to(x + 3.5 * sx, y);
                cr.stroke()?;
            }
            cr.new_sub_path();
            cr.arc(9.0, 9.0, 3.0, 0.0, TAU);
            cr.stroke()?;
        }
        Icon::Ellipse => {
            let m = cr.matrix();
            cr.translate(9.0, 9.0);
            cr.scale(6.75, 5.5);
            cr.new_sub_path();
            cr.arc(0.0, 0.0, 1.0, 0.0, TAU);
            cr.set_matrix(m);
            cr.stroke()?;
        }
        Icon::Pen => {
            cr.move_to(2.75, 13.0);
            cr.curve_to(4.25, 7.0, 6.75, 4.5, 8.0, 7.75);
            cr.curve_to(9.0, 10.5, 9.75, 14.25, 12.0, 11.75);
            cr.curve_to(13.25, 10.25, 14.25, 7.25, 15.25, 4.75);
            cr.stroke()?;
        }
        Icon::TextPill => {
            rounded_rect(cr, 1.75, 4.25, 14.5, 9.5, 4.75);
            cr.stroke()?;
            line(cr, 6.25, 7.4, 11.75, 7.4);
            line(cr, 9.0, 7.4, 9.0, 10.85);
            cr.stroke()?;
        }
        Icon::Line => {
            cr.move_to(4.25, 13.75);
            cr.line_to(13.75, 4.25);
            cr.stroke()?;
            dot(cr, 4.0, 14.0, 1.6)?;
            dot(cr, 14.0, 4.0, 1.6)?;
        }
        Icon::Marker => {
            cr.save()?;
            cr.set_line_width(3.25);
            cr.move_to(3.25, 12.25);
            cr.curve_to(5.5, 8.0, 7.75, 7.75, 8.75, 10.0);
            cr.curve_to(9.75, 12.25, 12.0, 11.5, 14.75, 6.25);
            cr.stroke()?;
            cr.restore()?;
            line(cr, 3.0, 15.75, 15.0, 15.75);
            cr.stroke()?;
        }
        Icon::Image => {
            rounded_rect(cr, 2.25, 3.25, 13.5, 11.5, 2.5);
            cr.stroke()?;
            cr.move_to(4.75, 12.25);
            cr.line_to(8.0, 8.75);
            cr.line_to(10.25, 11.0);
            cr.line_to(11.75, 9.5);
            cr.line_to(13.5, 11.5);
            cr.stroke()?;
            dot(cr, 11.75, 6.5, 1.3)?;
        }
        Icon::Lock => {
            rounded_rect(cr, 4.0, 8.25, 10.0, 7.25, 2.0);
            cr.stroke()?;
            cr.new_sub_path();
            cr.arc(9.0, 6.0, 2.75, PI, TAU);
            cr.line_to(11.75, 8.25);
            cr.move_to(6.25, 6.0);
            cr.line_to(6.25, 8.25);
            cr.stroke()?;
            dot(cr, 9.0, 11.85, 1.0)?;
        }
        Icon::Unlock => {
            rounded_rect(cr, 4.0, 8.25, 10.0, 7.25, 2.0);
            cr.stroke()?;
            cr.new_sub_path();
            cr.arc(9.0, 5.75, 2.75, PI, TAU - 0.55);
            cr.move_to(6.25, 5.75);
            cr.line_to(6.25, 8.25);
            cr.stroke()?;
            dot(cr, 9.0, 11.85, 1.0)?;
        }
        Icon::ScrollDown => {
            line(cr, 9.0, 3.0, 9.0, 12.25);
            cr.stroke()?;
            cr.move_to(5.25, 8.75);
            cr.line_to(9.0, 12.5);
            cr.line_to(12.75, 8.75);
            cr.stroke()?;
            line(cr, 4.25, 15.25, 13.75, 15.25);
            cr.stroke()?;
        }
        Icon::ScrollUp => {
            line(cr, 4.25, 2.75, 13.75, 2.75);
            cr.stroke()?;
            line(cr, 9.0, 5.75, 9.0, 15.0);
            cr.stroke()?;
            cr.move_to(5.25, 9.25);
            cr.line_to(9.0, 5.5);
            cr.line_to(12.75, 9.25);
            cr.stroke()?;
        }
        Icon::Check => {
            cr.move_to(3.75, 9.25);
            cr.line_to(7.5, 13.0);
            cr.line_to(14.5, 5.25);
            cr.stroke()?;
        }
    }
    Ok(())
}

/// Draws `icon` into a `size`×`size` box at the current origin.
pub fn draw_icon(
    cr: &cairo::Context,
    icon: Icon,
    size: f64,
    color: Rgba,
    badge: Option<Rgba>,
) -> Result<(), cairo::Error> {
    cr.save()?;
    cr.push_group();
    let k = size / GRID;
    cr.scale(k, k);
    draw_glyph(cr, icon, color)?;
    if let Some(badge) = badge {
        cr.save()?;
        cr.set_operator(cairo::Operator::Clear);
        dot(cr, 15.0, 3.0, 3.6)?;
        cr.restore()?;
        badge.set(cr);
        dot(cr, 15.0, 3.0, 2.3)?;
    }
    cr.pop_group_to_source()?;
    cr.paint()?;
    cr.restore()
}

/// An 18×18 Cairo icon whose stroke colour follows the CSS `color` of its button.
#[derive(Clone)]
pub struct IconView {
    area: DrawingArea,
    icon: Rc<Cell<Icon>>,
    badge: Rc<Cell<Option<Rgba>>>,
}

impl IconView {
    pub fn new(icon: Icon) -> Self {
        let area = DrawingArea::new();
        area.set_content_width(ICON_SIZE);
        area.set_content_height(ICON_SIZE);
        area.set_halign(gtk4::Align::Center);
        area.set_valign(gtk4::Align::Center);
        area.set_can_target(false);
        area.add_css_class("kw-icon");
        let icon = Rc::new(Cell::new(icon));
        let badge = Rc::new(Cell::new(None));
        {
            let icon = Rc::clone(&icon);
            let badge = Rc::clone(&badge);
            area.set_draw_func(move |area, cr, w, h| {
                let size = f64::from(w.min(h));
                cr.translate(
                    ((f64::from(w) - size) * 0.5).round(),
                    ((f64::from(h) - size) * 0.5).round(),
                );
                let color = Rgba::from(area.color());
                let _ = draw_icon(cr, icon.get(), size, color, badge.get());
            });
        }
        Self { area, icon, badge }
    }

    pub fn widget(&self) -> &DrawingArea {
        &self.area
    }

    pub fn set_icon(&self, icon: Icon) {
        if self.icon.replace(icon) != icon {
            self.area.queue_draw();
        }
    }

    pub fn set_badge(&self, badge: Option<Rgba>) {
        if self.badge.replace(badge) != badge {
            self.area.queue_draw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage(icon: Icon, scale: f64) -> Result<(usize, u8), Box<dyn std::error::Error>> {
        let px = (18.0 * scale).ceil() as i32;
        let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, px, px)?;
        {
            let cr = cairo::Context::new(&s)?;
            cr.scale(scale, scale);
            draw_icon(&cr, icon, 18.0, Rgba::new(0.0, 0.0, 0.0, 1.0), None)?;
        }
        s.flush();
        let stride = s.stride() as usize;
        let data = s.data()?;
        let mut lit = 0;
        let mut peak = 0u8;
        for y in 0..px as usize {
            for x in 0..px as usize {
                let a = data[y * stride + x * 4 + 3];
                peak = peak.max(a);
                if a > 24 {
                    lit += 1;
                }
            }
        }
        Ok((lit, peak))
    }

    #[test]
    fn every_icon_renders_crisp_ink_inside_its_box_at_1x_and_fractional_scale(
    ) -> Result<(), Box<dyn std::error::Error>> {
        for icon in Icon::ALL {
            for scale in [1.0, 4.0 / 3.0, 2.0] {
                let (lit, peak) = coverage(icon, scale)?;
                let area = (18.0 * scale).powi(2);
                assert!(
                    lit as f64 > area * 0.05,
                    "{icon:?}@{scale} has too little ink ({lit})"
                );
                assert!(
                    lit as f64 <= area * 0.62,
                    "{icon:?}@{scale} is a blob ({lit})"
                );
                assert!(
                    peak >= 230,
                    "{icon:?}@{scale} is blurry (peak alpha {peak})"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn muted_variants_differ_from_their_base_icon() -> Result<(), Box<dyn std::error::Error>> {
        assert_ne!(coverage(Icon::Mic, 1.0)?.0, coverage(Icon::MicOff, 1.0)?.0);
        assert_ne!(
            coverage(Icon::Camera, 1.0)?.0,
            coverage(Icon::CameraOff, 1.0)?.0
        );
        Ok(())
    }

    #[test]
    fn badge_paints_accent_dot_in_top_right() -> Result<(), Box<dyn std::error::Error>> {
        let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, 18, 18)?;
        {
            let cr = cairo::Context::new(&s)?;
            let accent = Rgba::new(0.0, 0.0, 1.0, 1.0);
            draw_icon(
                &cr,
                Icon::PinsTray,
                18.0,
                Rgba::new(0.0, 0.0, 0.0, 1.0),
                Some(accent),
            )?;
        }
        s.flush();
        let stride = s.stride() as usize;
        let data = s.data()?;
        let i = 3 * stride + 15 * 4;
        assert!(
            data[i] > 200 && data[i + 3] > 200,
            "badge must be blue and opaque"
        );
        Ok(())
    }
}
