use anyhow::{anyhow, Context, Result};
use std::time::Duration;
use wayland_client::protocol::wl_pointer::{Axis, AxisSource};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct ScrollState {
    manager: Option<ZwlrVirtualPointerManagerV1>,
    seat: Option<wl_seat::WlSeat>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ScrollState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "zwlr_virtual_pointer_manager_v1" && state.manager.is_none() {
                let mgr = registry.bind::<ZwlrVirtualPointerManagerV1, _, _>(
                    name,
                    version.min(2),
                    qh,
                    (),
                );
                state.manager = Some(mgr);
            } else if interface == "wl_seat" && state.seat.is_none() {
                let seat = registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(1), qh, ());
                state.seat = Some(seat);
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for ScrollState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_seat::WlSeat,
        _event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for ScrollState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrVirtualPointerManagerV1,
        _event: <ZwlrVirtualPointerManagerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for ScrollState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwlrVirtualPointerV1,
        _event: <ZwlrVirtualPointerV1 as wayland_client::Proxy>::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

const ABS_UNITS: i64 = 1000;

/// Encodes a logical coordinate inside `[min, min + span]` for `motion_absolute` using
/// thousandths-plus-one so Hyprland floors onto the exact target pixel rather than `x - 1`.
pub fn abs_units(value: i32, min: i32, span: i32) -> (u32, u32) {
    let extent = (i64::from(span.max(1)) * ABS_UNITS).clamp(1, i64::from(u32::MAX));
    let rel = i64::from(value) - i64::from(min);
    let pos = (rel * ABS_UNITS + 1).clamp(0, extent);
    (pos as u32, extent as u32)
}

fn monotonic_ms() -> u32 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    let ms = (ts.tv_sec as u128)
        .saturating_mul(1000)
        .saturating_add((ts.tv_nsec as u128) / 1_000_000);
    (ms & u128::from(u32::MAX)) as u32
}

/// Persistent Wayland virtual pointer for a scroll-capture run.
/// Keeping one virtual pointer open across the entire auto-scroll loop ensures
/// the compositor seat keeps its pointer device and clients keep `wl_pointer` focus.
pub struct VirtualScroll {
    conn: Connection,
    queue: EventQueue<ScrollState>,
    state: ScrollState,
    mgr: ZwlrVirtualPointerManagerV1,
    ptr: ZwlrVirtualPointerV1,
}

impl VirtualScroll {
    pub fn open() -> Result<Self> {
        let conn = Connection::connect_to_env().context("connect to Wayland for virtual scroll")?;
        let mut queue = conn.new_event_queue::<ScrollState>();
        let qh = queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut state = ScrollState {
            manager: None,
            seat: None,
        };
        queue
            .roundtrip(&mut state)
            .context("Wayland registry roundtrip failed")?;

        let mgr = state
            .manager
            .take()
            .ok_or_else(|| anyhow!("compositor does not expose zwlr_virtual_pointer_manager_v1"))?;
        let ptr = mgr.create_virtual_pointer(state.seat.as_ref(), &qh, ());
        queue
            .roundtrip(&mut state)
            .context("Wayland virtual pointer init failed")?;
        Ok(Self {
            conn,
            queue,
            state,
            mgr,
            ptr,
        })
    }

    /// Moves the virtual pointer onto `(x, y)` inside the compositor's global logical extent
    /// `(min_x, min_y, width, height)` so `wl_pointer::enter` targets the surface underneath.
    pub fn move_abs(&mut self, x: i32, y: i32, extent: (i32, i32, i32, i32)) -> Result<()> {
        let (min_x, min_y, total_w, total_h) = extent;
        if total_w <= 0 || total_h <= 0 {
            return Ok(());
        }
        let (xi, ew) = abs_units(x, min_x, total_w);
        let (yi, eh) = abs_units(y, min_y, total_h);
        self.ptr.motion_absolute(monotonic_ms(), xi, yi, ew, eh);
        self.ptr.frame();
        self.conn.flush().context("flush virtual pointer motion")?;
        self.queue
            .roundtrip(&mut self.state)
            .context("roundtrip virtual pointer motion")?;
        Ok(())
    }

    /// Sends a zero-delta relative motion event so the compositor updates `wl_pointer::enter`
    /// for the surface currently under the cursor (e.g. after `hyprctl dispatch movecursor`)
    /// without warping across asymmetric multi-monitor extents.
    pub fn nudge(&mut self) -> Result<()> {
        self.ptr.motion(monotonic_ms(), 0.0, 0.0);
        self.ptr.frame();
        self.conn.flush().context("flush virtual pointer nudge")?;
        self.queue
            .roundtrip(&mut self.state)
            .context("roundtrip virtual pointer nudge")?;
        Ok(())
    }

    /// Emits `steps` discrete vertical wheel ticks (`down = true` scrolls toward the bottom).
    pub fn scroll_vertical(&mut self, down: bool, steps: u32) -> Result<()> {
        let steps = steps.clamp(1, 24);
        let sign = if down { 1 } else { -1 };
        let value = f64::from(sign) * 15.0;
        for i in 0..steps {
            let ms = monotonic_ms();
            self.ptr.axis_source(AxisSource::Wheel);
            self.ptr
                .axis_discrete(ms, Axis::VerticalScroll, value, sign);
            self.ptr.frame();
            self.conn.flush().context("flush virtual scroll tick")?;
            if i + 1 < steps {
                std::thread::sleep(Duration::from_millis(18));
            }
        }
        self.ptr.axis_stop(monotonic_ms(), Axis::VerticalScroll);
        self.ptr.frame();
        self.conn.flush().context("flush virtual scroll stop")?;
        self.queue
            .roundtrip(&mut self.state)
            .context("roundtrip virtual scroll")?;
        Ok(())
    }
}

impl Drop for VirtualScroll {
    fn drop(&mut self) {
        self.ptr.destroy();
        self.mgr.destroy();
        let _ = self.conn.flush();
    }
}

/// Emits native Wayland vertical scroll-wheel ticks through `zwlr_virtual_pointer_v1`.
/// Positive `down = true` scrolls down toward the bottom of a page; `down = false` scrolls up.
pub fn inject_vertical_wheel(down: bool, steps: u32) -> Result<()> {
    let mut session = VirtualScroll::open()?;
    session.scroll_vertical(down, steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abs_units_maps_multi_monitor_and_negative_offsets_precisely() {
        assert_eq!(abs_units(0, 0, 4480), (1, 4_480_000));
        assert_eq!(abs_units(1920, 0, 4480), (1_920_001, 4_480_000));
        assert_eq!(abs_units(4480, 0, 4480), (4_480_000, 4_480_000));
        assert_eq!(abs_units(-100, -1920, 4480), (1_820_001, 4_480_000));
        assert_eq!(abs_units(-9999, 0, 1920), (0, 1_920_000));
    }

    #[test]
    #[ignore = "requires a live or sandboxed Wayland compositor with REAPER_SCROLL_TEST_POS"]
    fn sandbox_virtual_scroll_roundtrip() -> Result<()> {
        let raw = std::env::var("REAPER_SCROLL_TEST_POS")
            .context("set REAPER_SCROLL_TEST_POS=x,y,min_x,min_y,w,h,dir,steps")?;
        let parts: Vec<i32> = raw
            .split(',')
            .map(|s| s.parse::<i32>())
            .collect::<std::result::Result<_, _>>()?;
        anyhow::ensure!(parts.len() == 8, "expected 8 comma-separated ints");
        let mut vs = VirtualScroll::open()?;
        vs.move_abs(parts[0], parts[1], (parts[2], parts[3], parts[4], parts[5]))?;
        std::thread::sleep(Duration::from_millis(20));
        vs.scroll_vertical(parts[6] >= 0, parts[7].max(1) as u32)?;
        Ok(())
    }
}
