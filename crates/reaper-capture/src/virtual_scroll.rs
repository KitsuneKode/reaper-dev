use anyhow::{anyhow, Context, Result};
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_pointer::{Axis, AxisSource};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

struct ScrollState {
    manager: Option<ZwlrVirtualPointerManagerV1>,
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
            }
        }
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

/// Emits native Wayland vertical scroll-wheel ticks through `zwlr_virtual_pointer_v1`.
/// Positive `down = true` scrolls down toward the bottom of a page; `down = false` scrolls up.
pub fn inject_vertical_wheel(down: bool, steps: u32) -> Result<()> {
    let steps = steps.clamp(1, 24);
    let conn = Connection::connect_to_env().context("connect to Wayland for virtual scroll")?;
    let mut queue = conn.new_event_queue::<ScrollState>();
    let qh = queue.handle();
    let display = conn.display();
    let _registry = display.get_registry(&qh, ());
    let mut state = ScrollState { manager: None };
    queue
        .roundtrip(&mut state)
        .context("Wayland registry roundtrip failed")?;

    let mgr = state
        .manager
        .take()
        .ok_or_else(|| anyhow!("compositor does not expose zwlr_virtual_pointer_manager_v1"))?;
    let ptr = mgr.create_virtual_pointer(None, &qh, ());
    let started = Instant::now();
    let sign = if down { 1 } else { -1 };
    let value = f64::from(sign) * 15.0;

    for i in 0..steps {
        let ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        ptr.axis_source(AxisSource::Wheel);
        ptr.axis_discrete(ms, Axis::VerticalScroll, value, sign);
        ptr.frame();
        let _ = conn.flush();
        if i + 1 < steps {
            std::thread::sleep(Duration::from_millis(16));
        }
    }

    let _ = queue.roundtrip(&mut state);
    ptr.destroy();
    mgr.destroy();
    let _ = conn.flush();
    Ok(())
}
