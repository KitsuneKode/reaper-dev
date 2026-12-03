use super::{
    clamp_pos, gdk_monitors, move_pill_to_monitor, pill_monitor, place_pill, save_pill_pos,
    surface_window, PillPos, PillState, Prefs,
};
use gtk4::prelude::*;
use gtk4::{
    gdk, glib, ApplicationWindow, DrawingArea, EventControllerLegacy, GestureClick, Overlay,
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
const CURSOR_POLL: Duration = Duration::from_millis(8);
type DragPointer = Rc<dyn Fn((f64, f64), bool)>;

struct DragSurface {
    window: ApplicationWindow,
    monitor: gdk::Monitor,
    preview: ApplicationWindow,
}

struct Drag {
    origin: (f64, f64),
    grab: (f64, f64),
    size: (i32, i32),
    surfaces: Vec<DragSurface>,
    content: Overlay,
    samples: Vec<(Instant, f64, f64)>,
    moved: bool,
    polling: Arc<AtomicBool>,
}

impl Drop for Drag {
    fn drop(&mut self) {
        self.polling.store(false, Ordering::Relaxed);
        for surface in &self.surfaces {
            surface.window.close();
            surface.preview.close();
        }
        self.content.set_opacity(1.0);
    }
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
            self.content.set_opacity(1.0 / 255.0);
            self.content.queue_draw();
        }
        for surface in &self.surfaces {
            let geometry = surface.monitor.geometry();
            let left = (next.0 - f64::from(geometry.x())).round() as i32;
            let top = (next.1 - f64::from(geometry.y())).round() as i32;
            let visible = left < geometry.width()
                && top < geometry.height()
                && left + self.size.0 > 0
                && top + self.size.1 > 0;
            if visible {
                let pos = PillPos {
                    left,
                    bottom: geometry.height() - top - self.size.1,
                };
                place_pill(&surface.preview, Some(pos));
                if !surface.preview.is_visible() {
                    surface.preview.set_visible(true);
                }
                surface.preview.queue_draw();
            } else if surface.preview.is_visible() {
                surface.preview.set_visible(false);
            }
        }
        let now = Instant::now();
        self.samples
            .retain(|(time, _, _)| now.duration_since(*time) <= Duration::from_millis(90));
        self.samples.push((now, x, y));
    }

    fn momentum(&self, (x, y): (f64, f64)) -> (i32, i32) {
        let Some(&(at, x0, y0)) = self.samples.first() else {
            return (0, 0);
        };
        let seconds = at.elapsed().as_secs_f64().max(0.012);
        let project =
            |distance: f64| (distance * 0.065 / seconds).clamp(-180.0, 180.0).round() as i32;
        (project(x - x0), project(y0 - y))
    }

    fn destination(&self, (x, y): (f64, f64)) -> Option<(&gdk::Monitor, PillPos)> {
        let surface = self.surfaces.iter().min_by(|a, b| {
            let distance = |surface: &DragSurface| {
                let rect = surface.monitor.geometry();
                let px = x.clamp(f64::from(rect.x()), f64::from(rect.x() + rect.width() - 1));
                let py = y.clamp(f64::from(rect.y()), f64::from(rect.y() + rect.height() - 1));
                (px - x).hypot(py - y)
            };
            distance(a).total_cmp(&distance(b))
        })?;
        let geometry = surface.monitor.geometry();
        let pos = PillPos {
            left: (x - self.grab.0 - f64::from(geometry.x())).round() as i32,
            bottom: (f64::from(geometry.y() + geometry.height() - self.size.1) - y + self.grab.1)
                .round() as i32,
        };
        Some((&surface.monitor, pos))
    }
}

fn drag_surface(
    app: &gtk4::Application,
    monitor: gdk::Monitor,
    paintable: &gdk::Paintable,
    size: (i32, i32),
    pointer: DragPointer,
) -> DragSurface {
    let window = surface_window(app, "reaper-pill-window", "reaper-freeze", Layer::Overlay);
    window.set_monitor(Some(&monitor));
    for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
        window.set_anchor(edge, true);
    }
    window.set_cursor_from_name(Some("grabbing"));
    let background = DrawingArea::new();
    background.set_draw_func(|_, context, _, _| {
        context.set_source_rgba(0.0, 0.0, 0.0, 1.0 / 255.0);
        let _ = context.paint();
    });
    window.set_child(Some(&background));
    let preview = surface_window(app, "reaper-pill-window", "reaper-pill", Layer::Overlay);
    preview.set_monitor(Some(&monitor));
    preview.set_anchor(Edge::Bottom, true);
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
    let output = monitor.clone();
    events.connect_event(move |_, event| {
        let release = match event.event_type() {
            gdk::EventType::ButtonRelease => event
                .downcast_ref::<gdk::ButtonEvent>()
                .is_some_and(|event| event.button() == gdk::BUTTON_PRIMARY),
            gdk::EventType::MotionNotify | gdk::EventType::EnterNotify => false,
            _ => return glib::Propagation::Proceed,
        };
        if let Some((x, y)) = event.position() {
            let rect = output.geometry();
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
        preview,
    }
}

fn snap(
    pos: PillPos,
    (width, height): (i32, i32),
    size: (i32, i32),
    (vx, vy): (i32, i32),
) -> PillPos {
    let (max_x, max_y) = ((width - size.0).max(0), (height - size.1).max(0));
    let (edge_x, edge_y) = (EDGE_GAP.min(max_x / 2), EDGE_GAP.min(max_y / 2));
    let x = (pos.left + vx).clamp(edge_x, max_x - edge_x);
    let y = (pos.bottom + vy).clamp(edge_y, max_y - edge_y);
    let (_, left, bottom) = [
        (x - edge_x, edge_x, y),
        (max_x - edge_x - x, max_x - edge_x, y),
        (y - edge_y, x, edge_y),
        (max_y - edge_y - y, x, max_y - edge_y),
    ]
    .into_iter()
    .min_by_key(|&(distance, _, _)| distance)
    .unwrap_or((0, x, y));
    PillPos { left, bottom }
}

pub fn spring(
    win: &ApplicationWindow,
    pos: &Rc<Cell<Option<PillPos>>>,
    start: PillPos,
    finish: PillPos,
) {
    let animate = win.settings().is_gtk_enable_animations();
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
    let press = Rc::new(Cell::new(0u64));
    let handle_pointer: DragPointer = {
        let active = Rc::downgrade(&active);
        let win = win.clone();
        let pos = Rc::clone(pos);
        let path = path.to_owned();
        let prefs = Rc::clone(prefs);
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
            let momentum = drag.momentum(point);
            drag.update(point);
            if !drag.moved {
                let now = Instant::now();
                if last_tap.replace(Some(now)).is_some_and(|previous| {
                    now.duration_since(previous) <= Duration::from_millis(360)
                }) {
                    last_tap.set(None);
                    recenter();
                }
                return;
            }
            if let Some((monitor, raw)) = drag.destination(point) {
                let geometry = monitor.geometry();
                let monitor_size = (geometry.width(), geometry.height());
                let from = clamp_pos(raw, monitor_size, drag.size);
                let to = snap(from, monitor_size, drag.size, momentum);
                win.set_visible(false);
                pos.set(Some(from));
                move_pill_to_monitor(&win, &pos, monitor);
                place_pill(&win, Some(from));
                drag.content.set_opacity(1.0);
                win.set_visible(true);
                spring(&win, &pos, from, to);
                save_pill_pos(&path, Some(to), Some(monitor));
                let mut prefs = prefs.borrow_mut();
                prefs.pill_display = monitor.connector().map(String::from);
                prefs.save();
            }
        })
    };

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
        click.connect_pressed(move |gesture, _, x, y| {
            if state.borrow().recording || active.borrow().is_some() {
                return;
            }
            let Some(app) = win.application() else { return };
            let Some(monitor) = pill_monitor(&win) else {
                return;
            };
            let Some(point) = gesture.widget().and_then(|widget| {
                widget.compute_point(&win, &gtk4::graphene::Point::new(x as f32, y as f32))
            }) else {
                return;
            };
            let size = (win.width(), win.height());
            let rect = monitor.geometry();
            let start = pos.get().unwrap_or(PillPos {
                left: (rect.width() - size.0) / 2,
                bottom: win.margin(Edge::Bottom),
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
            let layer_pointer: DragPointer = {
                let pointer = Rc::clone(&pointer);
                Rc::new(move |point, release| {
                    if origin_cursor.is_none() || release {
                        pointer(point, release);
                    }
                })
            };
            let surfaces: Vec<_> = gdk_monitors()
                .into_iter()
                .map(|monitor| {
                    drag_surface(&app, monitor, &paintable, size, Rc::clone(&layer_pointer))
                })
                .collect();
            let polling = Arc::new(AtomicBool::new(true));
            *active.borrow_mut() = Some(Drag {
                origin: (
                    f64::from(rect.x() + start.left),
                    f64::from(rect.y() + rect.height() - start.bottom - size.1),
                ),
                size,
                grab: (f64::from(point.x()), f64::from(point.y())),
                surfaces,
                content: content.clone(),
                samples: Vec::new(),
                moved: false,
                polling: Arc::clone(&polling),
            });
            if let Some(drag) = active.borrow().as_ref() {
                for surface in &drag.surfaces {
                    surface.window.set_visible(true);
                }
            }
            let generation = press.get().wrapping_add(1);
            press.set(generation);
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
                glib::timeout_add_local(CURSOR_POLL, move || {
                    if !polling.load(Ordering::Relaxed) {
                        return glib::ControlFlow::Break;
                    }
                    if let Some(point) = receive.try_iter().last() {
                        pointer(point, false);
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
    ear.add_controller(click);
    Rc::new(move || {
        active.take();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn momentum_changes_which_edge_receives_the_pill() {
        let release = PillPos {
            left: 350,
            bottom: 280,
        };
        let size = (200, 44);
        assert_eq!(snap(release, (1000, 700), size, (0, 0)).bottom, 8);
        assert_eq!(snap(release, (1000, 700), size, (-180, 0)).left, 8);
    }
}
