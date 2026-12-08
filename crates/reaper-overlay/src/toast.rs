//! The post-capture corner thumbnail (progressive disclosure: a clean draggable squircle at
//! rest; corner micro-actions and Copy / Open / Delete pills on hover) and the shot countdown.

use crate::bridge_client::BridgeClient;
use crate::fixed_thumb::{self, DRAG_PAD};
use crate::glass::{self, GlassTheme};
use crate::icons::{Icon, IconView};
use crate::pins_tray;
use crate::provenance::Source;
use crate::sfx::{self, Sound};
use gtk4::accessible::Property as A11y;
use gtk4::gdk_pixbuf::Pixbuf;
use gtk4::prelude::*;
use gtk4::ApplicationWindow;
use gtk4::{
    cairo, gdk, gio, glib, Align, Application, Box as GtkBox, Button, DragSource, DrawingArea,
    EventControllerMotion, Label, Orientation, Overlay,
};
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The thumbnail's longest side, in logical pixels.
pub const THUMB_LONG: f64 = 248.0;
pub const THUMB_RADIUS: f64 = 14.0;
const AUTO_DISMISS: Duration = Duration::from_secs(9);

/// A `w`×`h` capture fitted into the thumbnail: long side 248, short side at least 112.
pub fn thumb_size(w: i32, h: i32) -> (i32, i32) {
    let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let s = THUMB_LONG / w.max(h);
    let (tw, th) = (w * s, h * s);
    (
        tw.clamp(112.0, THUMB_LONG).round() as i32,
        th.clamp(112.0, THUMB_LONG).round() as i32,
    )
}

/// Paints a capture cover-fitted into a squircle with a hairline rim and a soft top sheen.
pub fn draw_thumbnail(
    cr: &cairo::Context,
    w: f64,
    h: f64,
    image: Option<&Pixbuf>,
    theme: GlassTheme,
    hovered: bool,
) -> Result<(), cairo::Error> {
    cr.save()?;
    glass::rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, THUMB_RADIUS);
    cr.clip_preserve();
    if theme == GlassTheme::Light {
        cr.set_source_rgba(0.86, 0.88, 0.92, 0.92);
    } else {
        cr.set_source_rgba(0.08, 0.08, 0.10, 0.92);
    }
    cr.fill()?;
    if let Some(pb) = image {
        let (iw, ih) = (f64::from(pb.width()), f64::from(pb.height()));
        let s = (w / iw).max(h / ih);
        cr.save()?;
        cr.translate((w - iw * s) * 0.5, (h - ih * s) * 0.5);
        cr.scale(s, s);
        cr.set_source_pixbuf(pb, 0.0, 0.0);
        cr.source().set_filter(cairo::Filter::Good);
        cr.paint()?;
        cr.restore()?;
    }
    if hovered {
        let scrim = cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
        scrim.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.42);
        scrim.add_color_stop_rgba(0.5, 0.0, 0.0, 0.0, 0.30);
        scrim.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.46);
        cr.set_source(&scrim)?;
        cr.paint()?;
    }
    let sheen = cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
    sheen.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.10);
    sheen.add_color_stop_rgba(0.25, 1.0, 1.0, 1.0, 0.0);
    cr.set_source(&sheen)?;
    cr.paint()?;
    cr.restore()?;
    glass::rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, THUMB_RADIUS);
    if theme == GlassTheme::Light {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.14);
    } else {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.18);
    }
    cr.set_line_width(1.0);
    cr.stroke()?;
    glass::rounded_rect(cr, 1.5, 1.5, w - 3.0, h - 3.0, THUMB_RADIUS - 1.0);
    cr.set_source_rgba(1.0, 1.0, 1.0, if hovered { 0.10 } else { 0.16 });
    cr.stroke()
}

/// The logical size of a capture's drag preview: the box it was dragged out of, never larger.
pub fn drag_preview_size(box_w: i32, box_h: i32) -> (i32, i32) {
    (
        box_w.clamp(1, THUMB_LONG as i32),
        box_h.clamp(1, THUMB_LONG as i32),
    )
}

/// Gives `drag` a preview of the capture painted at exactly `size` logical pixels (crisp
/// from a 2× pixbuf, squircle, rim and sheen, no hover scrim) with a soft shadow, held so
/// the point `grab` it was picked up at stays under the pointer.
pub fn set_drag_preview(
    drag: &gdk::Drag,
    image: Option<Pixbuf>,
    size: (i32, i32),
    grab: (f64, f64),
) {
    let (w, h) = drag_preview_size(size.0, size.1);
    let canvas = DrawingArea::new();
    canvas.set_content_width(w);
    canvas.set_content_height(h);
    canvas.set_draw_func(move |_, cr, cw, ch| {
        let _ = draw_thumbnail(
            cr,
            f64::from(cw),
            f64::from(ch),
            image.as_ref(),
            crate::current_theme(),
            false,
        );
    });
    let wrap = GtkBox::new(Orientation::Vertical, 0);
    wrap.add_css_class("ct-drag-icon");
    wrap.set_halign(Align::Start);
    wrap.set_valign(Align::Start);
    wrap.set_margin_top(DRAG_PAD);
    wrap.set_margin_bottom(DRAG_PAD);
    wrap.set_margin_start(DRAG_PAD);
    wrap.set_margin_end(DRAG_PAD);
    wrap.append(&canvas);
    gtk4::DragIcon::for_drag(drag).set_child(Some(&wrap));
    let (hx, hy) = fixed_thumb::drag_hotspot(grab, (w, h), DRAG_PAD);
    drag.set_hotspot(hx, hy);
}

/// A `DragSource` that offers `path` as PNG bytes and a file, with a `size` preview of
/// `image` lifted from the grabbed point. `on_drag` hears `true` as the drag starts and
/// `false` as it ends (`ended` says whether it was dropped rather than cancelled).
pub fn capture_drag_source(
    path: PathBuf,
    image: Rc<RefCell<Option<Pixbuf>>>,
    size: (i32, i32),
    on_drag: impl Fn(bool) + 'static,
    ended: impl Fn(bool) + 'static,
) -> DragSource {
    let source = DragSource::new();
    source.set_actions(gdk::DragAction::COPY);
    let grab = Rc::new(Cell::new((0.0, 0.0)));
    {
        let grab = Rc::clone(&grab);
        source.connect_prepare(move |_, x, y| {
            grab.set((x, y));
            Some(drag_content(&path))
        });
    }
    let on_drag = Rc::new(on_drag);
    {
        let on_drag = Rc::clone(&on_drag);
        source.connect_drag_begin(move |_, drag| {
            on_drag(true);
            set_drag_preview(drag, image.borrow().clone(), size, grab.get());
        });
    }
    let cancelled = Rc::new(Cell::new(false));
    {
        let cancelled = Rc::clone(&cancelled);
        source.connect_drag_cancel(move |_, _, _| {
            cancelled.set(true);
            false
        });
    }
    source.connect_drag_end(move |_, _, _| {
        on_drag(false);
        ended(!cancelled.replace(false));
    });
    source
}

/// What a drop target gets: the file (as a file list and `text/uri-list`), the PNG bytes
/// themselves and the plain path.
fn drag_content(path: &Path) -> gdk::ContentProvider {
    let mut parts = vec![pins_tray::uri_provider(&[path.to_path_buf()])];
    if let Ok(png) = std::fs::read(path) {
        parts.insert(
            0,
            gdk::ContentProvider::for_bytes("image/png", &glib::Bytes::from_owned(png)),
        );
    }
    gdk::ContentProvider::new_union(&parts)
}

fn corner_button(icon: Icon, label: &'static str, halign: Align, valign: Align) -> Button {
    let btn = Button::new();
    btn.set_child(Some(IconView::new(icon).widget()));
    btn.add_css_class("ct-corner");
    btn.set_halign(halign);
    btn.set_valign(valign);
    btn.update_property(&[A11y::Label(label)]);
    crate::attach_custom_tooltip(&btn, label, "");
    btn
}

fn pill(label: &str) -> Button {
    let btn = Button::with_label(label);
    btn.add_css_class("ct-pill");
    btn
}

fn flash(label: &glib::WeakRef<Label>, text: &str) {
    let Some(l) = label.upgrade() else {
        return;
    };
    l.set_text(text);
    l.add_css_class("is-shown");
    let weak = l.downgrade();
    glib::timeout_add_local_once(Duration::from_millis(1400), move || {
        if let Some(l) = weak.upgrade() {
            l.remove_css_class("is-shown");
        }
    });
}

fn local_ocr(path: &Path) -> Result<Option<String>, String> {
    crate::ocr::read_saved(path, &crate::ocr::preferred_language()).map_err(|e| format!("{e:#}"))
}

/// The CleanShot-style corner thumbnail for a saved capture.
pub fn show_thumbnail(
    app: &Application,
    client: &Rc<RefCell<BridgeClient>>,
    source: Source,
    status: &str,
) {
    let path = thumbnail_path(&source);
    let Some(win) = crate::corner_window(app) else {
        return;
    };
    let dims = Pixbuf::file_info(&path).map_or((16, 10), |(_, w, h)| (w, h));
    let (tw, th) = thumb_size(dims.0, dims.1);

    let root = Overlay::new();
    root.add_css_class("ct-root");
    root.set_size_request(tw, th);
    root.set_cursor_from_name(Some("grab"));
    root.update_property(&[A11y::Label("Screenshot thumbnail: drag it into any app")]);

    let image: Rc<RefCell<Option<Pixbuf>>> = Rc::new(RefCell::new(None));
    let hovered = Rc::new(Cell::new(false));
    let canvas = DrawingArea::new();
    canvas.set_content_width(tw);
    canvas.set_content_height(th);
    canvas.set_can_target(false);
    {
        let image = Rc::clone(&image);
        let hovered = Rc::clone(&hovered);
        canvas.set_draw_func(move |_, cr, w, h| {
            let _ = draw_thumbnail(
                cr,
                f64::from(w),
                f64::from(h),
                image.borrow().as_ref(),
                crate::current_theme(),
                hovered.get(),
            );
        });
    }
    root.set_child(Some(&canvas));
    {
        let image = Rc::clone(&image);
        let canvas = canvas.downgrade();
        pins_tray::load_pixbuf(path.clone(), tw * 2, th * 2, move |pb| {
            if let Some(pb) = pb {
                *image.borrow_mut() = Some(pb);
            }
            if let Some(c) = canvas.upgrade() {
                c.queue_draw();
            }
        });
    }

    let controls = Overlay::new();
    controls.add_css_class("ct-controls");
    let fill = GtkBox::new(Orientation::Vertical, 0);
    fill.set_can_target(false);
    controls.set_child(Some(&fill));
    let close_b = corner_button(Icon::Close, "Close", Align::Start, Align::Start);
    let pin_b = corner_button(Icon::Pin, "Pin", Align::End, Align::Start);
    let edit_b = corner_button(Icon::Annotate, "Annotate", Align::Start, Align::End);
    let ocr_b = corner_button(Icon::Text, "Copy text", Align::End, Align::End);
    for b in [&close_b, &pin_b, &edit_b, &ocr_b] {
        controls.add_overlay(b);
    }
    let pills = GtkBox::new(pills_orientation(tw), 6);
    pills.set_halign(Align::Center);
    pills.set_valign(Align::Center);
    let copy_b = pill("Copy");
    let open_b = pill("Open");
    let delete_b = pill("Delete");
    delete_b.add_css_class("ct-danger");
    open_b.update_property(&[A11y::Label("Open in Reaper Preview and Annotate")]);
    delete_b.update_property(&[A11y::Label("Move to Trash")]);
    pills.append(&copy_b);
    pills.append(&open_b);
    pills.append(&delete_b);
    controls.add_overlay(&pills);
    controls.set_measure_overlay(&pills, true);
    root.add_overlay(&controls);
    root.set_measure_overlay(&controls, true);

    let note = Label::new(None);
    note.add_css_class("ct-flash");
    note.set_halign(Align::Center);
    note.set_valign(Align::End);
    note.set_margin_bottom(10);
    note.set_margin_start(6);
    note.set_margin_end(6);
    note.set_wrap(true);
    note.set_wrap_mode(gtk4::pango::WrapMode::WordChar);
    note.set_justify(gtk4::Justification::Center);
    note.set_can_target(false);
    root.add_overlay(&note);

    let frame = GtkBox::new(Orientation::Vertical, 0);
    frame.add_css_class("ct-frame");
    frame.add_css_class("is-entering");
    frame.append(&root);
    win.set_child(Some(&frame));

    let busy = Rc::new(Cell::new(false));
    let launched = Rc::new(Cell::new(false));
    let close_now = {
        let win = win.downgrade();
        move || {
            if let Some(w) = win.upgrade() {
                w.close();
            }
        }
    };
    let launch_preview: Rc<dyn Fn()> = {
        let win = win.downgrade();
        let frame = frame.downgrade();
        let app = app.downgrade();
        let client = Rc::clone(client);
        let source = source.clone();
        let launched = Rc::clone(&launched);
        Rc::new(move || {
            if launched.replace(true) {
                return;
            }
            if let Some(f) = frame.upgrade() {
                f.add_css_class("is-launching");
            }
            if let Some(app) = app.upgrade() {
                crate::quick_annotate::open_from_corner(&app, &client, source.clone(), true);
            }
            let win = win.clone();
            glib::timeout_add_local_once(Duration::from_millis(140), move || {
                if let Some(w) = win.upgrade() {
                    w.close();
                }
            });
        })
    };
    let note_ref = note.downgrade();

    {
        let close_now = close_now.clone();
        close_b.connect_clicked(move |_| close_now());
    }
    {
        let close_now = close_now.clone();
        let app = app.downgrade();
        let p = path.clone();
        pin_b.connect_clicked(move |_| {
            close_now();
            if let Some(app) = app.upgrade() {
                sfx::play(Sound::Pin);
                crate::open_floating_pin(&app, &p, false);
            }
        });
    }
    {
        let launch_preview = Rc::clone(&launch_preview);
        edit_b.connect_clicked(move |_| launch_preview());
    }
    {
        let p = path.clone();
        let note = note_ref.clone();
        copy_b.connect_clicked(move |_| {
            let p = p.clone();
            let note = note.clone();
            pins_tray::in_background(
                move || pins_tray::copy_image_file(&p),
                move |ok| {
                    if ok {
                        sfx::play(Sound::Copy);
                    }
                    flash(&note, if ok { "Copied" } else { "Couldn't copy" });
                },
            );
        });
    }
    {
        let launch_preview = Rc::clone(&launch_preview);
        open_b.connect_clicked(move |_| launch_preview());
    }
    {
        let source = source.clone();
        let note = note_ref.clone();
        let busy = Rc::clone(&busy);
        let close_now = close_now.clone();
        let app = app.downgrade();
        delete_b.connect_clicked(move |_| {
            if busy.replace(true) {
                return;
            }
            let source = source.clone();
            let note = note.clone();
            let busy = Rc::clone(&busy);
            let close_now = close_now.clone();
            let app = app.clone();
            pins_tray::in_background(
                move || move_to_trash(&source, &reaper_core::project::projects_dir()),
                move |ok| {
                    busy.set(false);
                    if !ok {
                        flash(&note, "Couldn't move to Trash");
                        return;
                    }
                    close_now();
                    if let Some(ui) = crate::ui() {
                        ui.tray.refresh();
                    }
                    crate::notify_captures_changed();
                    if let Some(app) = app.upgrade() {
                        crate::show_shot_status(&app, "Moved to Trash");
                    }
                },
            );
        });
    }
    {
        let p = source.picture.clone().unwrap_or_else(|| path.clone());
        let note = note_ref.clone();
        let client = Rc::clone(client);
        let busy = Rc::clone(&busy);
        ocr_b.connect_clicked(move |_| {
            if busy.replace(true) {
                return;
            }
            flash(&note, "Reading text…");
            let p = p.clone();
            let note = note.clone();
            let mut bridge = client.borrow().clone();
            let busy = Rc::clone(&busy);
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || match local_ocr(&p)? {
                    Some(text) if text.is_empty() => Ok(0),
                    Some(text) => {
                        let n = text.chars().count();
                        pins_tray::copy_text("text/plain;charset=utf-8", text)
                            .map_err(|e| e.to_string())?;
                        Ok(n)
                    }
                    None => {
                        bridge.refresh_token();
                        bridge
                            .ocr_image(&p.to_string_lossy())
                            .map(|t| t.chars().count())
                    }
                })
                .await;
                busy.set(false);
                match result {
                    Ok(Ok(0)) => flash(&note, "No text found"),
                    Ok(Ok(n)) => {
                        sfx::play(Sound::Copy);
                        flash(&note, &format!("Copied {n} characters"));
                    }
                    Ok(Err(e)) => {
                        eprintln!("reaper-overlay: OCR failed: {e}");
                        flash(&note, "Couldn't read text");
                    }
                    Err(_) => flash(&note, "Couldn't read text"),
                }
            });
        });
    }

    let dragging = Rc::new(Cell::new(false));
    let source_ctl = {
        let dragging = Rc::clone(&dragging);
        let root_ref = root.downgrade();
        let close_now = close_now.clone();
        capture_drag_source(
            path.clone(),
            Rc::clone(&image),
            (tw, th),
            move |active| {
                dragging.set(active);
                if let Some(r) = root_ref.upgrade() {
                    if active {
                        r.add_css_class("is-dragging");
                    } else {
                        r.remove_css_class("is-dragging");
                    }
                }
            },
            move |dropped| {
                if dropped {
                    close_now();
                }
            },
        )
    };
    root.add_controller(source_ctl);

    let click = gtk4::GestureClick::new();
    click.set_button(1);
    {
        let dragging = Rc::clone(&dragging);
        let launch_preview = Rc::clone(&launch_preview);
        click.connect_released(move |_, n, _, _| {
            if n == 1 && !dragging.get() {
                launch_preview();
            }
        });
    }
    canvas.set_can_target(true);
    canvas.add_controller(click);

    {
        let frame = frame.downgrade();
        win.connect_map(move |_| {
            let frame = frame.clone();
            glib::idle_add_local_once(move || {
                if let Some(f) = frame.upgrade() {
                    f.remove_css_class("is-entering");
                }
            });
        });
    }

    let motion = EventControllerMotion::new();
    {
        let h = Rc::clone(&hovered);
        let c = canvas.downgrade();
        let r = root.downgrade();
        motion.connect_enter(move |_, _, _| {
            h.set(true);
            if let Some(r) = r.upgrade() {
                r.add_css_class("is-hovered");
            }
            if let Some(c) = c.upgrade() {
                c.queue_draw();
            }
        });
        let h = Rc::clone(&hovered);
        let c = canvas.downgrade();
        let r = root.downgrade();
        let started_leave = Rc::new(Cell::new(Instant::now()));
        let started_for_leave = Rc::clone(&started_leave);
        motion.connect_leave(move |_| {
            h.set(false);
            started_for_leave.set(Instant::now());
            if let Some(r) = r.upgrade() {
                r.remove_css_class("is-hovered");
            }
            if let Some(c) = c.upgrade() {
                c.queue_draw();
            }
        });
        let weak = win.downgrade();
        let started_for_timer = Rc::clone(&started_leave);
        win.add_controller(motion);
        {
            let image = Rc::clone(&image);
            win.connect_close_request(move |_| {
                image.borrow_mut().take();
                glib::Propagation::Proceed
            });
        }
        win.present();
        if !status.is_empty() {
            flash(&note_ref, status);
        }
        glib::timeout_add_local(Duration::from_millis(500), move || {
            let Some(w) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if started_for_timer.get().elapsed() >= AUTO_DISMISS
                && !hovered.get()
                && !busy.get()
                && !dragging.get()
            {
                w.close();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
}

/// Pills sit in a row on a wide thumbnail and in a column on a narrow (tall) one.
fn pills_orientation(thumb_width: i32) -> Orientation {
    if thumb_width < 210 {
        Orientation::Vertical
    } else {
        Orientation::Horizontal
    }
}

/// Moves a capture's picture to the Trash and removes its Studio copy (the project, the
/// media link and its sidecar). The pixels stay in the Trash, so nothing is lost for good.
/// A capture with no picture in the screenshots folder has its media file trashed instead.
pub fn move_to_trash(source: &Source, projects: &Path) -> std::io::Result<()> {
    let trash = |path: &Path| {
        gio::File::for_path(path)
            .trash(gio::Cancellable::NONE)
            .map_err(std::io::Error::other)
    };
    let picture = source.picture.as_deref().filter(|p| p.exists());
    match (picture, source.media.as_deref()) {
        (Some(picture), _) => trash(picture)?,
        (None, Some(media)) => trash(media)?,
        (None, None) => trash(&source.path)?,
    }
    if let Some(id) = source.project_id.as_deref() {
        if let Err(error) = reaper_core::project::delete_project(projects, id) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("reaper-overlay: couldn't remove the Studio copy: {error}");
            }
        }
    }
    if let Some(media) = source.media.as_deref() {
        let _ = std::fs::remove_file(crate::provenance::links_path(media));
        let _ = std::fs::remove_file(media);
    }
    Ok(())
}

/// Ends through one callback on completion or Escape.
pub fn countdown(
    app: &Application,
    secs: u32,
    complete: impl FnOnce(bool) + 'static,
) -> Option<glib::WeakRef<ApplicationWindow>> {
    let secs = secs.clamp(1, 10);
    if gdk::Display::default().is_none() || !gtk4_layer_shell::is_supported() {
        glib::timeout_add_local_once(Duration::from_secs(u64::from(secs)), move || complete(true));
        return None;
    }
    let Some(monitor) = crate::recording_overlay_monitor() else {
        complete(false);
        return None;
    };
    let win = crate::surface_window(app, "reaper-count-window", "reaper-toast", Layer::Overlay);
    win.set_monitor(Some(&monitor));
    win.set_keyboard_mode(gtk4_layer_shell::KeyboardMode::Exclusive);
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        win.set_anchor(edge, false);
    }
    let body = GtkBox::new(Orientation::Vertical, 2);
    body.add_css_class("count-body");
    let number = Label::new(Some(&secs.to_string()));
    number.add_css_class("count-number");
    let trail = Label::new(None);
    trail.add_css_class("count-trail");
    trail.set_use_markup(true);
    trail.set_markup(&trail_markup(secs, secs));
    body.append(&number);
    body.append(&trail);
    body.append(&Label::new(Some("Esc cancels")));
    win.set_child(Some(&glass::glass_surface(
        &body,
        28.0,
        &crate::theme_cell(),
    )));
    win.connect_map(|win| {
        if let Some(surface) = win.surface() {
            surface.set_input_region(Some(&cairo::Region::create()));
        }
    });
    let keys = gtk4::EventControllerKey::new();
    let weak = win.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gdk::Key::Escape {
            if let Some(win) = weak.upgrade() {
                win.close();
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    win.add_controller(keys);
    let done = Rc::new(RefCell::new(Some(complete)));
    let cancelled = Rc::clone(&done);
    win.connect_close_request(move |_| {
        if let Some(callback) = cancelled.take() {
            callback(false);
        }
        glib::Propagation::Proceed
    });
    win.present();
    let left = Cell::new(secs);
    let weak = win.downgrade();
    let clock_window = weak.clone();
    glib::timeout_add_local(Duration::from_secs(1), move || {
        let Some(win) = clock_window.upgrade().filter(|win| win.is_visible()) else {
            return glib::ControlFlow::Break;
        };
        let remaining = left.get() - 1;
        left.set(remaining);
        if remaining == 0 {
            let callback = done.take();
            win.close();
            if let Some(callback) = callback {
                glib::timeout_add_local_once(Duration::from_millis(180), move || callback(true));
            }
            return glib::ControlFlow::Break;
        }
        number.set_text(&remaining.to_string());
        trail.set_markup(&trail_markup(secs, remaining));
        glib::ControlFlow::Continue
    });
    Some(weak)
}

/// `3 · 2 · 1` with the current number bright and the rest quiet. Digits only, so the
/// markup is built from nothing outside the overlay.
pub fn trail_markup(total: u32, current: u32) -> String {
    (1..=total)
        .rev()
        .map(|n| {
            if n == current {
                format!("<b>{n}</b>")
            } else {
                format!("<span alpha=\"45%\">{n}</span>")
            }
        })
        .collect::<Vec<_>>()
        .join("<span alpha=\"35%\"> · </span>")
}

/// Where the thumbnail opens a capture from: its media file when it has one.
pub fn thumbnail_path(source: &Source) -> PathBuf {
    source.media.clone().unwrap_or_else(|| source.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnails_keep_aspect_inside_the_card() {
        assert_eq!(thumb_size(2560, 1440), (248, 140));
        assert_eq!(thumb_size(1080, 1920), (140, 248));
        assert_eq!(
            thumb_size(4000, 400),
            (248, 112),
            "very wide is held at a usable height"
        );
        assert_eq!(thumb_size(100, 100), (248, 248));
    }

    #[test]
    fn drag_preview_is_never_larger_than_the_thumbnail_box() {
        for (w, h) in [
            (2560, 1440),
            (1080, 1920),
            (4000, 400),
            (100, 100),
            (7680, 4320),
        ] {
            let (tw, th) = thumb_size(w, h);
            let (dw, dh) = drag_preview_size(tw, th);
            assert_eq!((dw, dh), (tw, th), "{w}x{h}: preview is the box it left");
            assert!(dw <= THUMB_LONG as i32 && dh <= THUMB_LONG as i32);
        }
        assert_eq!(
            drag_preview_size(496, 310),
            (248, 248),
            "a 2x size is never passed through"
        );
        assert_eq!(drag_preview_size(0, -3), (1, 1));
    }

    #[test]
    fn drag_hotspot_lifts_from_the_grab_inside_the_shadow_pad() {
        let (tw, th) = thumb_size(2560, 1440);
        assert_eq!(
            fixed_thumb::drag_hotspot((60.0, 30.0), (tw, th), DRAG_PAD),
            (60 + DRAG_PAD, 30 + DRAG_PAD)
        );
        for grab in [
            (-20.0, -20.0),
            (1e4, 1e4),
            (0.0, f64::from(th)),
            (f64::NAN, 5.0),
        ] {
            let (hx, hy) = fixed_thumb::drag_hotspot(grab, (tw, th), DRAG_PAD);
            assert!((DRAG_PAD..DRAG_PAD + tw).contains(&hx), "{grab:?} -> {hx}");
            assert!((DRAG_PAD..DRAG_PAD + th).contains(&hy), "{grab:?} -> {hy}");
        }
    }

    #[test]
    fn countdown_trail_highlights_the_current_number() {
        let m = trail_markup(3, 2);
        assert!(m.starts_with("<span alpha=\"45%\">3</span>"));
        assert!(m.contains("<b>2</b>"));
        assert!(m.ends_with("<span alpha=\"45%\">1</span>"));
        assert_eq!(m.matches(" · ").count(), 2);
    }

    #[test]
    fn thumbnail_squircle_is_clear_outside_and_hover_dims_for_controls(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let pb = Pixbuf::new(gtk4::gdk_pixbuf::Colorspace::Rgb, true, 8, 64, 40).ok_or("pixbuf")?;
        pb.fill(0xf0f0_f0ff);
        let alpha_and_luma = |hovered: bool| -> Result<(u8, u8), Box<dyn std::error::Error>> {
            let mut s = cairo::ImageSurface::create(cairo::Format::ARgb32, 248, 140)?;
            {
                let cr = cairo::Context::new(&s)?;
                draw_thumbnail(&cr, 248.0, 140.0, Some(&pb), GlassTheme::Dark, hovered)?;
            }
            s.flush();
            let stride = s.stride() as usize;
            let d = s.data()?;
            Ok((d[3], d[70 * stride + 124 * 4 + 1]))
        };
        let (corner, rest) = alpha_and_luma(false)?;
        let (_, hover) = alpha_and_luma(true)?;
        assert_eq!(corner, 0, "outside the squircle stays clear");
        assert!(rest > 200, "the capture shows through at rest: {rest}");
        assert!(
            hover < rest,
            "hover scrim keeps the pills legible: {hover} < {rest}"
        );
        let p = PathBuf::from("/m/shot-1.png");
        let s = Source {
            path: PathBuf::from("/d/draft.png"),
            media: Some(p.clone()),
            ..Source::default()
        };
        assert_eq!(thumbnail_path(&s), p);
        Ok(())
    }
}
