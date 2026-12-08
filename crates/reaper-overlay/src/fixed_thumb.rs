//! A paintable that reports a fixed logical size while painting a (usually 2× HiDPI)
//! texture cover-fitted inside it, so a `Picture` holding a decoded thumbnail never grows
//! to the texture's pixel size. Also the drag geometry shared by every draggable capture.

use gtk4::glib;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, graphene, prelude::*};

mod imp {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    pub struct FixedThumb {
        pub inner: RefCell<Option<gdk::Paintable>>,
        pub size: Cell<(i32, i32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FixedThumb {
        const NAME: &'static str = "ReaperFixedThumb";
        type Type = super::FixedThumb;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for FixedThumb {}

    impl PaintableImpl for FixedThumb {
        fn flags(&self) -> gdk::PaintableFlags {
            gdk::PaintableFlags::STATIC_SIZE | gdk::PaintableFlags::STATIC_CONTENTS
        }

        fn intrinsic_width(&self) -> i32 {
            self.size.get().0
        }

        fn intrinsic_height(&self) -> i32 {
            self.size.get().1
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            let (w, h) = self.size.get();
            f64::from(w) / f64::from(h.max(1))
        }

        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            let Some(inner) = self.inner.borrow().clone() else {
                return;
            };
            let Some(snap) = snapshot.downcast_ref::<gtk4::Snapshot>() else {
                return;
            };
            let (iw, ih) = (
                f64::from(inner.intrinsic_width().max(1)),
                f64::from(inner.intrinsic_height().max(1)),
            );
            let (dx, dy, dw, dh) = cover_rect(iw, ih, width, height);
            snap.push_clip(&graphene::Rect::new(0.0, 0.0, width as f32, height as f32));
            snap.save();
            snap.translate(&graphene::Point::new(dx as f32, dy as f32));
            inner.snapshot(snap, dw, dh);
            snap.restore();
            snap.pop();
        }
    }
}

glib::wrapper! {
    pub struct FixedThumb(ObjectSubclass<imp::FixedThumb>) @implements gdk::Paintable;
}

impl FixedThumb {
    /// Wraps `inner` so it measures exactly `w`×`h` logical pixels.
    pub fn new(inner: &impl IsA<gdk::Paintable>, w: i32, h: i32) -> Self {
        let thumb: Self = glib::Object::new();
        thumb.imp().inner.replace(Some(inner.clone().upcast()));
        thumb.imp().size.set((w.max(1), h.max(1)));
        thumb
    }
}

/// Room around a drag preview for its shadow; the hotspot is offset by it.
pub const DRAG_PAD: i32 = 12;

/// Where an `iw`×`ih` image lands when cover-fitted into `w`×`h`: `(x, y, width, height)`.
pub fn cover_rect(iw: f64, ih: f64, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let s = (w / iw.max(1.0)).max(h / ih.max(1.0));
    let (dw, dh) = (iw * s, ih * s);
    ((w - dw) * 0.5, (h - dh) * 0.5, dw, dh)
}

/// `w`×`h` shrunk (never grown) to fit inside `max_w`×`max_h`, keeping its aspect.
pub fn fit_within(w: i32, h: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let s = (f64::from(max_w) / w).min(f64::from(max_h) / h).min(1.0);
    (
        ((w * s).round() as i32).clamp(1, max_w.max(1)),
        ((h * s).round() as i32).clamp(1, max_h.max(1)),
    )
}

/// The drag surface's hotspot for a grab at `grab` on a `size` preview drawn `pad` pixels
/// inside its surface (room for a shadow): the grabbed point stays under the pointer, and a
/// grab on or past an edge is held on the preview.
pub fn drag_hotspot(grab: (f64, f64), size: (i32, i32), pad: i32) -> (i32, i32) {
    let clamp = |v: f64, len: i32| {
        let max = f64::from((len - 1).max(0));
        if v.is_finite() {
            v.round().clamp(0.0, max) as i32
        } else {
            0
        }
    };
    (clamp(grab.0, size.0) + pad, clamp(grab.1, size.1) + pad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_fills_the_box_and_centres_the_overflow() {
        let (x, y, w, h) = cover_rect(496.0, 310.0, 124.0, 78.0);
        assert!(w >= 124.0 - 1e-9 && h >= 78.0 - 1e-9);
        assert!((x + w * 0.5 - 62.0).abs() < 1e-9 && (y + h * 0.5 - 39.0).abs() < 1e-9);
        assert_eq!(
            cover_rect(248.0, 156.0, 124.0, 78.0),
            (0.0, 0.0, 124.0, 78.0)
        );
    }

    #[test]
    fn fit_within_never_grows_and_keeps_aspect() {
        assert_eq!(fit_within(960, 600, 420, 260), (416, 260));
        assert_eq!(fit_within(1080, 1920, 420, 260), (146, 260));
        assert_eq!(fit_within(100, 50, 420, 260), (100, 50));
        assert_eq!(fit_within(0, 0, 420, 260), (1, 1));
    }

    #[test]
    fn hotspot_keeps_the_grabbed_point_and_clamps_edges() {
        assert_eq!(drag_hotspot((40.0, 20.0), (248, 140), 0), (40, 20));
        assert_eq!(drag_hotspot((40.0, 20.0), (248, 140), 12), (52, 32));
        assert_eq!(drag_hotspot((-5.0, 900.0), (248, 140), 12), (12, 151));
        assert_eq!(drag_hotspot((f64::NAN, 1e9), (124, 78), 0), (0, 77));
        assert_eq!(drag_hotspot((3.0, 3.0), (0, 0), 4), (4, 4));
    }
}
