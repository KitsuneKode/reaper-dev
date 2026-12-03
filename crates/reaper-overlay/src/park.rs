//! Keeps the pill out of its own recordings: where it should sit while a monitor, window or
//! region is being captured, in Hyprland's global layout coordinates.

/// A rectangle in layout pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new((x, y, w, h): (i32, i32, i32, i32)) -> Self {
        Self { x, y, w, h }
    }

    fn right(self) -> i32 {
        self.x + self.w
    }

    fn bottom(self) -> i32 {
        self.y + self.h
    }

    pub fn intersects(self, o: Self) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

/// Where the pill goes for the length of a recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Park {
    /// Already out of frame.
    Stay,
    /// Onto another, unrecorded monitor (bottom centre).
    Monitor(String),
    /// Nowhere is out of frame: hidden until the recording stops.
    Hide,
}

/// Any output touched by the capture is unavailable to the pill.
pub fn plan(capture: Rect, current: Rect, monitors: &[(String, Rect)]) -> Park {
    if !current.intersects(capture) {
        return Park::Stay;
    }
    monitors
        .iter()
        .filter(|(_, monitor)| !monitor.intersects(capture))
        .max_by_key(|(_, monitor)| i64::from(monitor.w) * i64::from(monitor.h))
        .map_or(Park::Hide, |(name, _)| Park::Monitor(name.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn a_screen_recording_parks_the_pill_on_the_other_monitor_or_hides_it() {
        let left = ("DP-1".to_owned(), r(0, 0, 2560, 1440));
        let right = ("HDMI-A-1".to_owned(), r(2560, 0, 1920, 1080));
        let pill = left.1;
        let both = [left.clone(), right.clone()];
        assert_eq!(plan(left.1, pill, &both), Park::Monitor("HDMI-A-1".into()));
        assert_eq!(
            plan(right.1, pill, &both),
            Park::Stay,
            "pill isn't recorded"
        );
        assert_eq!(plan(left.1, pill, &[left]), Park::Hide, "the only monitor");
    }

    #[test]
    fn a_window_recording_excludes_its_entire_output() {
        let mon = ("DP-1".to_owned(), r(0, 0, 2560, 1440));
        let pill_output = mon.1;
        let window = r(400, 300, 1700, 1000);
        let other = ("HDMI-A-1".to_owned(), r(2560, 0, 1920, 1080));
        assert_eq!(
            plan(window, pill_output, &[mon.clone(), other]),
            Park::Monitor("HDMI-A-1".into())
        );
        assert_eq!(plan(window, pill_output, &[mon]), Park::Hide);
    }
}
