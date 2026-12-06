use super::{
    gdk_monitors, pill_monitor, pill_viewport, place_pill, save_pill_pos,
    surface_window, PillPos, PillState, PillViewport, Prefs,
};
use gtk4::prelude::*;
use gtk4::{
    gdk, glib, ApplicationWindow, EventControllerLegacy, GestureClick, Overlay,
    Picture, Snapshot,
};
use gtk4_layer_shell::{Edge, Layer, LayerShell};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

const ACTIVATION_DISTANCE: f64 = 4.0;
const EDGE_GAP: i32 = 8;
const SNAP_DISTANCE: i32 = 24;
const THROW_SPEED: f64 = 1400.0;
const VELOCITY_WINDOW: Duration = Duration::from_millis(90);
const CURSOR_POLL: Duration = Duration::from_millis(16);
const MOTION_GRACE: Duration = Duration::from_millis(20);
type DragPointer = Rc<dyn Fn((f64, f64), bool)>;

struct DragSurface {
    window: ApplicationWindow,
    monitor: gdk::Monitor,
    viewport: PillViewport,
    preview: ApplicationWindow,
    last_pos: Option<PillPos>,
}

struct Drag {
    win: ApplicationWindow,
    origin: (f64, f64),
    grab: (f64, f64),
    size: (i32, i32),
    surfaces: Vec<DragSurface>,
    content: Overlay,
    samples: Vec<(Instant, f64, f64)>,
    moved: bool,
    allow_tap_recenter: bool,
    polling: Arc<AtomicBool>,
}

impl Drop for Drag {
    fn drop(&mut self) {
        self.polling.store(false, Ordering::Relaxed);
        self.win.set_cursor_from_name(None);
        for surface in &self.surfaces {
            surface.window.close();
            surface.preview.close();
        }
        self.content.set_opacity(1.0);
    }
}

fn can_start_drag(recording: bool, starting: bool, saving: bool, has_active: bool) -> bool {
    let _ = recording;
    !starting && !saving && !has_active
}

fn drag_origin(
    cursor: Option<super::hypr::CursorPos>,
    grab: (f64, f64),
    fallback: (f64, f64),
) -> (f64, f64) {
    cursor.map_or(fallback, |point| (point.x - grab.0, point.y - grab.1))
}

impl Drag {
    fn update(&mut self, (x, y): (f64, f64)) {
        let next = (x - self.grab.0, y - self.grab.1);
        let dx = next.0 - self.origin.0;
        let dy = next.1 - self.origin.1;
        if !self.moved {
            if dx.hypot(dy) < ACTIVATION_DISTANCE {
                return;
            }
            self.moved = true;
            self.win.set_cursor_from_name(Some("grabbing"));
            self.content.set_opacity(1.0 / 255.0);
            self.content.queue_draw();
            for surface in &self.surfaces {
                surface.window.set_visible(true);
            }
        }
        for surface in &mut self.surfaces {
            let geometry = surface.viewport.rect;
            let mut left = (next.0 - f64::from(geometry.x())).round() as i32;
            let mut top = (next.1 - f64::from(geometry.y())).round() as i32;
            let visible = left < geometry.width()
                && top < geometry.height()
                && left + self.size.0 > 0
                && top + self.size.1 > 0;
            let [a, b, c, d] = surface.viewport.reserved;
            if a > 0 {
                left = left.max(a);
            }
            if b > 0 {
                top = top.max(b);
            }
            if c > 0 {
                left = left.min(geometry.width() - c - self.size.0);
            }
            if d > 0 {
                top = top.min(geometry.height() - d - self.size.1);
            }
            if visible {
                let pos = PillPos {
                    left,
                    bottom: geometry.height() - top - self.size.1,
                };
                if surface.last_pos != Some(pos) {
                    surface.last_pos = Some(pos);
                    place_pill(&surface.preview, Some(pos));
                }
                if !surface.preview.is_visible() {
                    surface.preview.set_visible(true);
                }
            } else if surface.preview.is_visible() {
                surface.last_pos = None;
                surface.preview.set_visible(false);
            }
        }
        let now = Instant::now();
        self.samples
            .retain(|(time, _, _)| now.duration_since(*time) <= VELOCITY_WINDOW);
        self.samples.push((now, x, y));
    }

    fn velocity(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let now = Instant::now();
        let Some(&(at, x0, y0)) = self
            .samples
            .iter()
            .find(|(time, ..)| now.duration_since(*time) <= VELOCITY_WINDOW)
        else {
            return (0.0, 0.0);
        };
        let seconds = now.duration_since(at).as_secs_f64().max(0.012);
        ((x - x0) / seconds, (y0 - y) / seconds)
    }

    fn destination(&self, (x, y): (f64, f64)) -> Option<(&gdk::Monitor, PillViewport, PillPos)> {
        let surface = self.surfaces.iter().min_by(|a, b| {
            let distance = |surface: &DragSurface| {
                let rect = surface.viewport.rect;
                let px = x.clamp(f64::from(rect.x()), f64::from(rect.x() + rect.width() - 1));
                let py = y.clamp(f64::from(rect.y()), f64::from(rect.y() + rect.height() - 1));
                (px - x).hypot(py - y)
            };
            distance(a).total_cmp(&distance(b))
        })?;
        let geometry = surface.viewport.rect;
        let pos = PillPos {
            left: (x - self.grab.0 - f64::from(geometry.x())).round() as i32,
            bottom: (f64::from(geometry.y() + geometry.height() - self.size.1) - y + self.grab.1)
                .round() as i32,
        };
        Some((&surface.monitor, surface.viewport, pos))
    }
}

fn drag_surface(
    app: &gtk4::Application,
    monitor: gdk::Monitor,
    viewport: PillViewport,
    paintable: &gdk::Paintable,
    size: (i32, i32),
    pointer: DragPointer,
    cancel: Rc<dyn Fn()>,
) -> DragSurface {
    let window = surface_window(app, "reaper-pill-window", "reaper-freeze", Layer::Overlay);
    window.set_monitor(Some(&monitor));
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.set_cursor_from_name(Some("grabbing"));
    let background = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    background.add_css_class("reaper-drag-catcher");
    background.set_hexpand(true);
    background.set_vexpand(true);
    window.set_child(Some(&background));
    let preview = surface_window(app, "reaper-pill-window", "reaper-drag", Layer::Overlay);
    preview.set_monitor(Some(&monitor));
    preview.set_anchor(Edge::Bottom, true);
    preview.set_anchor(Edge::Left, true);
    let image = Picture::for_paintable(paintable);
    image.set_can_shrink(false);
    image.set_size_request(size.0, size.1);
    preview.set_child(Some(&image));
    preview.connect_map(|window| {
        if let Some(surface) = window.surface() {
            surface.set_input_region(Some(&gtk4::cairo::Region::create()));
        }
    });

    let events = EventControllerLegacy::new();
    let output = viewport.rect;
    events.connect_event(move |_, event| {
        if event.event_type() == gdk::EventType::KeyPress {
            if event
                .downcast_ref::<gdk::KeyEvent>()
                .is_some_and(|key| key.keyval() == gdk::Key::Escape)
            {
                cancel();
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        let release = match event.event_type() {
            gdk::EventType::ButtonRelease => event
                .downcast_ref::<gdk::ButtonEvent>()
                .is_some_and(|event| event.button() == gdk::BUTTON_PRIMARY),
            gdk::EventType::MotionNotify | gdk::EventType::EnterNotify => false,
            _ => return glib::Propagation::Proceed,
        };
        if let Some((x, y)) = event.position() {
            let rect = output;
            let global = (f64::from(rect.x()) + x, f64::from(rect.y()) + y);
            if release {
                let point = super::hypr::cursor_pos().map_or(global, |point| (point.x, point.y));
                pointer(point, true);
            } else if event.event_type() == gdk::EventType::MotionNotify {
                pointer(global, false);
            }
        }
        glib::Propagation::Stop
    });
    window.add_controller(events);
    DragSurface {
        window,
        monitor,
        viewport,
        preview,
        last_pos: None,
    }
}

fn settle(pos: PillPos, viewport: PillViewport, size: (i32, i32), (vx, vy): (f64, f64)) -> PillPos {
    let pos = viewport.clamp(pos, size);
    let (min, max) = viewport.bounds(size, 0);
    let (inner_min, inner_max) = viewport.bounds(size, EDGE_GAP);
    if vx.hypot(vy) >= THROW_SPEED {
        let tx = match vx {
            v if v > 0.0 => f64::from(inner_max.left - pos.left) / v,
            v if v < 0.0 => f64::from(inner_min.left - pos.left) / v,
            _ => f64::INFINITY,
        }
        .max(0.0);
        let ty = match vy {
            v if v > 0.0 => f64::from(inner_max.bottom - pos.bottom) / v,
            v if v < 0.0 => f64::from(inner_min.bottom - pos.bottom) / v,
            _ => f64::INFINITY,
        }
        .max(0.0);
        let time = tx.min(ty);
        let mut target = PillPos {
            left: pos.left + (vx * time).round() as i32,
            bottom: pos.bottom + (vy * time).round() as i32,
        };
        if tx <= ty {
            target.left = if vx > 0.0 {
                inner_max.left
            } else {
                inner_min.left
            };
        } else {
            target.bottom = if vy > 0.0 {
                inner_max.bottom
            } else {
                inner_min.bottom
            };
        }
        return viewport.clamp(target, size);
    }
    [
        (
            pos.left - min.left,
            PillPos {
                left: inner_min.left,
                ..pos
            },
        ),
        (
            max.left - pos.left,
            PillPos {
                left: inner_max.left,
                ..pos
            },
        ),
        (
            pos.bottom - min.bottom,
            PillPos {
                bottom: inner_min.bottom,
                ..pos
            },
        ),
        (
            max.bottom - pos.bottom,
            PillPos {
                bottom: inner_max.bottom,
                ..pos
            },
        ),
    ]
    .into_iter()
    .min_by_key(|(distance, _)| *distance)
    .filter(|(distance, _)| *distance <= SNAP_DISTANCE)
    .map_or(pos, |(_, target)| target)
}

pub fn spring(
    win: &ApplicationWindow,
    pos: &Rc<Cell<Option<PillPos>>>,
    start: PillPos,
    finish: PillPos,
) {
    let animate = !super::glass::reduce_motion();
    if !animate || start == finish {
        pos.set(Some(finish));
        place_pill(win, Some(finish));
        return;
    }
    let started = Instant::now();
    let pos = Rc::clone(pos);
    let expected = Cell::new(pos.get());
    win.add_tick_callback(move |win, _| {
        if !win.is_mapped() || pos.get() != expected.get() {
            return glib::ControlFlow::Break;
        }
        let t = started.elapsed().as_secs_f64();
        let progress = 1.0 - (1.0 + 28.0 * t) * (-28.0 * t).exp();
        let mix = |a, b| a + (f64::from(b - a) * progress).round() as i32;
        let done = t >= 0.24;
        let next = Some(if done {
            finish
        } else {
            PillPos {
                left: mix(start.left, finish.left),
                bottom: mix(start.bottom, finish.bottom),
            }
        });
        expected.set(next);
        pos.set(next);
        place_pill(win, next);
        if done {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub fn connect(
    win: &ApplicationWindow,
    ear: &gtk4::Box,
    extra_handles: &[&gtk4::Widget],
    content: &gtk4::Overlay,
    pos: &Rc<Cell<Option<PillPos>>>,
    path: &Path,
    prefs: &Rc<RefCell<Prefs>>,
    state: &Rc<RefCell<PillState>>,
    recenter: &Rc<dyn Fn()>,
    menu: &Rc<dyn Fn()>,
) -> Rc<dyn Fn()> {
    let active = Rc::new(RefCell::new(None::<Drag>));
    let last_tap = Rc::new(Cell::new(None::<Instant>));
    let last_motion = Rc::new(Cell::new(None::<Instant>));
    let press = Rc::new(Cell::new(0u64));
    let cancel: Rc<dyn Fn()> = {
        let active = Rc::clone(&active);
        Rc::new(move || {
            active.take();
        })
    };
    let handle_pointer: DragPointer = {
        let active = Rc::downgrade(&active);
        let win = win.clone();
        let pos = Rc::clone(pos);
        let path = path.to_owned();
        let prefs = Rc::clone(prefs);
        let state = Rc::clone(state);
        let recenter = Rc::clone(recenter);
        Rc::new(move |point, release| {
            let Some(active) = active.upgrade() else {
                return;
            };
            if !release {
                if let Some(drag) = active.borrow_mut().as_mut() {
                    drag.update(point);
                }
                return;
            }
            let Some(mut drag) = active.take() else {
                return;
            };
            let velocity = if super::glass::reduce_motion() {
                (0.0, 0.0)
            } else {
                drag.velocity(point)
            };
            drag.update(point);
            if !drag.moved {
                if drag.allow_tap_recenter {
                    let now = Instant::now();
                    if last_tap.replace(Some(now)).is_some_and(|previous| {
                        now.duration_since(previous) <= Duration::from_millis(360)
                    }) {
                        last_tap.set(None);
                        recenter();
                    }
                }
                return;
            }
            if let Some((monitor, viewport, raw)) = drag.destination(point) {
                let from = viewport.clamp(raw, drag.size);
                let to = settle(from, viewport, drag.size, velocity);
                let target_monitor = monitor.clone();
                let current_conn = LayerShell::monitor(&win)
                    .or_else(|| pill_monitor(&win))
                    .and_then(|m| m.connector());
                let same_monitor = current_conn == target_monitor.connector();
                let recording = state.borrow().recording;
                pos.set(Some(from));
                if !recording {
                    save_pill_pos(&path, Some(to), Some(&target_monitor));
                    let mut prefs = prefs.borrow_mut();
                    prefs.pill_display = target_monitor.connector().map(String::from);
                    prefs.save();
                }
                if same_monitor {
                    place_pill(&win, Some(from));
                    drag.content.set_opacity(1.0);
                    spring(&win, &pos, from, to);
                } else {
                    let win_c = win.clone();
                    let pos_c = Rc::clone(&pos);
                    let content_c = drag.content.clone();
                    win.set_visible(false);
                    glib::idle_add_local_once(move || {
                        win_c.set_monitor(Some(&target_monitor));
                        pos_c.set(Some(from));
                        place_pill(&win_c, Some(from));
                        content_c.set_opacity(1.0);
                        win_c.set_visible(true);
                        spring(&win_c, &pos_c, from, to);
                    });
                }
            }
        })
    };

    // Wayland keeps the implicit button grab on the pill window across motion and release,
    // including when dragging outside the pill or across monitors. Capturing motion, release,
    // and Escape on the pill window directly keeps drag responsive without relying on the
    // overlay catcher taking pointer focus.
    {
        let events = EventControllerLegacy::new();
        events.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let active = Rc::clone(&active);
        let pointer = Rc::clone(&handle_pointer);
        let last_motion = Rc::clone(&last_motion);
        events.connect_event(move |_, event| {
            let drag_meta = active
                .borrow()
                .as_ref()
                .map(|drag| (drag.origin, drag.grab, drag.moved));
            let Some((origin, grab, moved)) = drag_meta else {
                return glib::Propagation::Proceed;
            };
            match event.event_type() {
                gdk::EventType::MotionNotify => {
                    let global = super::hypr::cursor_pos()
                        .map(|point| (point.x, point.y))
                        .or_else(|| event.position().map(|(x, y)| (origin.0 + x, origin.1 + y)));
                    if let Some(point) = global {
                        last_motion.set(Some(Instant::now()));
                        pointer(point, false);
                    }
                    if moved || active.borrow().as_ref().is_some_and(|drag| drag.moved) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                gdk::EventType::ButtonRelease => {
                    if !event
                        .downcast_ref::<gdk::ButtonEvent>()
                        .is_some_and(|btn| btn.button() == gdk::BUTTON_PRIMARY)
                    {
                        return glib::Propagation::Proceed;
                    }
                    let point = super::hypr::cursor_pos()
                        .map(|point| (point.x, point.y))
                        .or_else(|| event.position().map(|(x, y)| (origin.0 + x, origin.1 + y)))
                        .unwrap_or((origin.0 + grab.0, origin.1 + grab.1));
                    pointer(point, true);
                    glib::Propagation::Stop
                }
                gdk::EventType::KeyPress => {
                    if event
                        .downcast_ref::<gdk::KeyEvent>()
                        .is_some_and(|key| key.keyval() == gdk::Key::Escape)
                    {
                        active.take();
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                }
                _ => glib::Propagation::Proceed,
            }
        });
        win.add_controller(events);
    }

    let attach_handle = |widget: &gtk4::Widget, allow_menu: bool| {
        let click = GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        {
            let win = win.clone();
            let active = Rc::clone(&active);
            let pos = Rc::clone(pos);
            let state = Rc::clone(state);
            let menu = Rc::clone(menu);
            let press = Rc::clone(&press);
            let content = content.clone();
            let pointer = Rc::clone(&handle_pointer);
            let cancel = Rc::clone(&cancel);
            let last_motion = Rc::clone(&last_motion);
            click.connect_pressed(move |gesture, _, x, y| {
                let state = state.borrow();
                if !can_start_drag(
                    state.recording,
                    state.starting,
                    state.saving,
                    active.borrow().is_some(),
                ) {
                    return;
                }
                let Some(app) = win.application() else { return };
                let Some(monitor) = pill_monitor(&win).or_else(super::pointer_gdk_monitor) else {
                    return;
                };
                let Some(point) = gesture.widget().and_then(|widget| {
                    widget.compute_point(&win, &gtk4::graphene::Point::new(x as f32, y as f32))
                }) else {
                    return;
                };
                let size = (win.width(), win.height());
                let Some(viewport) = pill_viewport(&monitor) else {
                    return;
                };
                let rect = viewport.rect;
                let start = pos.get().unwrap_or_else(|| {
                    let bottom = win.margin(Edge::Bottom);
                    let left = if win.is_anchor(Edge::Left) {
                        win.margin(Edge::Left)
                    } else {
                        let (min, max) = viewport.bounds(size, 0);
                        (min.left + max.left) / 2
                    };
                    PillPos { left, bottom }
                });
                let snapshot = Snapshot::new();
                let Some(parent) = content.parent() else {
                    return;
                };
                parent.snapshot_child(&content, &snapshot);
                let bounds = gtk4::graphene::Size::new(size.0 as f32, size.1 as f32);
                let Some(paintable) = snapshot.to_paintable(Some(&bounds)) else {
                    return;
                };
                let origin_cursor = super::hypr::cursor_pos();
                let grab = (f64::from(point.x()), f64::from(point.y()));
                let fallback_origin = (
                    f64::from(rect.x() + start.left),
                    f64::from(rect.y() + rect.height() - start.bottom - size.1),
                );
                let origin = drag_origin(origin_cursor, grab, fallback_origin);
                last_motion.set(None);
                let layer_pointer: DragPointer = {
                    let pointer = Rc::clone(&pointer);
                    let last_motion = Rc::clone(&last_motion);
                    Rc::new(move |point, release| {
                        if !release {
                            last_motion.set(Some(Instant::now()));
                        }
                        pointer(point, release);
                    })
                };
                let surfaces: Vec<_> = gdk_monitors()
                    .into_iter()
                    .filter_map(|monitor| {
                        let viewport = pill_viewport(&monitor)?;
                        Some(drag_surface(
                            &app,
                            monitor,
                            viewport,
                            &paintable,
                            size,
                            Rc::clone(&layer_pointer),
                            Rc::clone(&cancel),
                        ))
                    })
                    .collect();
                let polling = Arc::new(AtomicBool::new(true));
                *active.borrow_mut() = Some(Drag {
                    win: win.clone(),
                    origin,
                    size,
                    grab,
                    surfaces,
                    content: content.clone(),
                    samples: Vec::new(),
                    moved: false,
                    allow_tap_recenter: allow_menu,
                    polling: Arc::clone(&polling),
                });
                let generation = press.get().wrapping_add(1);
                press.set(generation);
                if allow_menu {
                    let press = Rc::clone(&press);
                    let held = Rc::clone(&active);
                    let menu = Rc::clone(&menu);
                    glib::timeout_add_local_once(Duration::from_millis(420), move || {
                        if press.get() == generation
                            && held.borrow().as_ref().is_some_and(|drag| !drag.moved)
                        {
                            held.take();
                            menu();
                        }
                    });
                }
                // Hyprland can direct the held pointer to the original layer even after another
                // output is crossed. Absolute samples keep the preview moving during that grab.
                if let Some(origin) = origin_cursor {
                    let (send, receive) = mpsc::channel();
                    let worker = Arc::clone(&polling);
                    thread::spawn(move || {
                        let mut previous = origin;
                        while worker.load(Ordering::Relaxed) {
                            let started = Instant::now();
                            if let Some(point) = super::hypr::cursor_pos() {
                                if point != previous && send.send((point.x, point.y)).is_err() {
                                    break;
                                }
                                previous = point;
                            }
                            thread::sleep(CURSOR_POLL.saturating_sub(started.elapsed()));
                        }
                    });
                    let pointer = Rc::clone(&pointer);
                    let last_motion = Rc::clone(&last_motion);
                    glib::timeout_add_local(CURSOR_POLL, move || {
                        if !polling.load(Ordering::Relaxed) {
                            return glib::ControlFlow::Break;
                        }
                        let native_fresh = last_motion
                            .get()
                            .is_some_and(|at| at.elapsed() < MOTION_GRACE);
                        if let Some(point) = receive.try_iter().last() {
                            if !native_fresh {
                                pointer(point, false);
                            }
                        }
                        glib::ControlFlow::Continue
                    });
                }
            });
        }
        {
            let active = Rc::clone(&active);
            let pointer = Rc::clone(&handle_pointer);
            click.connect_released(move |gesture, _, _, _| {
                if !gesture.current_event().is_some_and(|event| {
                    matches!(
                        event.event_type(),
                        gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd
                    )
                }) {
                    return;
                }
                let start = active
                    .borrow()
                    .as_ref()
                    .map(|drag| (drag.origin.0 + drag.grab.0, drag.origin.1 + drag.grab.1));
                if let Some(point) = super::hypr::cursor_pos()
                    .map(|point| (point.x, point.y))
                    .or(start)
                {
                    pointer(point, true);
                }
            });
        }
        widget.add_controller(click);
    };

    attach_handle(ear.upcast_ref(), true);
    for handle in extra_handles {
        attach_handle(handle, false);
    }
    cancel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_drag_while_recording_but_not_while_starting_saving_or_active() {
        assert!(can_start_drag(false, false, false, false));
        assert!(can_start_drag(true, false, false, false));
        assert!(!can_start_drag(false, true, false, false));
        assert!(!can_start_drag(false, false, true, false));
        assert!(!can_start_drag(true, false, false, true));
    }

    #[test]
    fn uses_cursor_origin_when_available_and_falls_back_otherwise() {
        let cursor = Some(super::super::hypr::CursorPos {
            x: 1131.0,
            y: 1394.0,
        });
        assert_eq!(
            drag_origin(cursor, (11.0, 22.0), (0.0, 1372.0)),
            (1120.0, 1372.0)
        );
        assert_eq!(
            drag_origin(None, (11.0, 22.0), (960.0, 1372.0)),
            (960.0, 1372.0)
        );
    }

    #[test]
    fn settles_only_near_an_edge_or_after_a_throw() {
        let viewport = PillViewport {
            rect: gdk::Rectangle::new(0, 0, 1000, 700),
            reserved: [12, 44, 20, 32],
        };
        let center = PillPos {
            left: 350,
            bottom: 280,
        };
        let size = (200, 44);
        assert_eq!(settle(center, viewport, size, (0.0, 0.0)), center);
        assert_eq!(settle(center, viewport, size, (650.0, 0.0)), center);
        let near_left = PillPos { left: 35, ..center };
        assert_eq!(settle(near_left, viewport, size, (0.0, 0.0)).left, 20);
        assert_eq!(settle(center, viewport, size, (-1500.0, 0.0)).left, 20);
        assert_eq!(settle(center, viewport, size, (1500.0, 0.0)).left, 772);
        assert_eq!(settle(center, viewport, size, (0.0, 1500.0)).bottom, 604);
        assert_eq!(settle(center, viewport, size, (0.0, -1500.0)).bottom, 40);
    }
}
