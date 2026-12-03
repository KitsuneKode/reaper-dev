use crate::wayland_probe::DmaBufFormatInfo;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols_hyprland::toplevel_mapping::v1::client::{
    hyprland_toplevel_mapping_manager_v1::HyprlandToplevelMappingManagerV1,
    hyprland_toplevel_window_mapping_handle_v1::{self, HyprlandToplevelWindowMappingHandleV1},
};

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToplevelDescriptor {
    pub identifier: String,
    pub app_id: String,
    pub title: String,
    pub hyprland_address: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToplevelCaptureProbe {
    pub toplevel: ToplevelDescriptor,
    pub buffer_size: (u32, u32),
    pub dmabuf_device_bytes: usize,
    pub dmabuf_formats: Vec<DmaBufFormatInfo>,
    pub stopped: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct NegotiatedDmaBuf {
    pub fourcc: u32,
    pub modifier: u64,
}

/// Intersects compositor-advertised DMA-BUF formats/modifiers with encoder-supported ones,
/// preferring non-linear tiled modifiers before `DRM_FORMAT_MOD_LINEAR`.
pub fn intersect_dmabuf_formats(
    compositor: &[(u32, Vec<u64>)],
    encoder: &[(u32, Vec<u64>)],
) -> Option<NegotiatedDmaBuf> {
    let mut linear_fallback: Option<NegotiatedDmaBuf> = None;
    for (fourcc, comp_mods) in compositor {
        let Some((_, enc_mods)) = encoder.iter().find(|(f, _)| f == fourcc) else {
            continue;
        };
        for &m in comp_mods {
            if m == DRM_FORMAT_MOD_INVALID || !enc_mods.contains(&m) {
                continue;
            }
            if m != DRM_FORMAT_MOD_LINEAR {
                return Some(NegotiatedDmaBuf {
                    fourcc: *fourcc,
                    modifier: m,
                });
            }
            if linear_fallback.is_none() {
                linear_fallback = Some(NegotiatedDmaBuf {
                    fourcc: *fourcc,
                    modifier: m,
                });
            }
        }
    }
    linear_fallback
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixedCanvasFit {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub dst_w: u32,
    pub dst_h: u32,
}

impl FixedCanvasFit {
    /// Fits a dynamically resized toplevel window onto a fixed hardware-encoder canvas
    /// without restarting the encoder or distorting aspect ratio.
    pub fn compute(canvas_w: u32, canvas_h: u32, src_w: u32, src_h: u32) -> Self {
        let cw = canvas_w.max(2);
        let ch = canvas_h.max(2);
        let sw = src_w.max(1);
        let sh = src_h.max(1);
        let scale = (f64::from(cw) / f64::from(sw)).min(f64::from(ch) / f64::from(sh));
        let dst_w = ((f64::from(sw) * scale).round() as u32).clamp(2, cw);
        let dst_h = ((f64::from(sh) * scale).round() as u32).clamp(2, ch);
        let dst_x = (cw.saturating_sub(dst_w)) / 2;
        let dst_y = (ch.saturating_sub(dst_h)) / 2;
        Self {
            canvas_w: cw,
            canvas_h: ch,
            dst_x,
            dst_y,
            dst_w,
            dst_h,
        }
    }
}

struct HandleEntry {
    handle: ExtForeignToplevelHandleV1,
    identifier: String,
    app_id: String,
    title: String,
    hyprland_address: Option<String>,
    closed: bool,
}

struct ToplevelState {
    entries: HashMap<u32, HandleEntry>,
    buffer_size: (u32, u32),
    dmabuf_device_bytes: usize,
    dmabuf_formats: Vec<DmaBufFormatInfo>,
    session_done: bool,
    session_stopped: bool,
}

impl ToplevelState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            buffer_size: (0, 0),
            dmabuf_device_bytes: 0,
            dmabuf_formats: Vec::new(),
            session_done: false,
            session_stopped: false,
        }
    }

    fn reset_session(&mut self) {
        self.buffer_size = (0, 0);
        self.dmabuf_device_bytes = 0;
        self.dmabuf_formats.clear();
        self.session_done = false;
        self.session_stopped = false;
    }
}

fn fourcc_label(f: u32) -> String {
    f.to_le_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ToplevelState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for ToplevelState {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            let key = toplevel.id().protocol_id();
            state.entries.insert(
                key,
                HandleEntry {
                    handle: toplevel,
                    identifier: String::new(),
                    app_id: String::new(),
                    title: String::new(),
                    hyprland_address: None,
                    closed: false,
                },
            );
        }
    }

    wayland_client::event_created_child!(ToplevelState, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for ToplevelState {
    fn event(
        state: &mut Self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let key = proxy.id().protocol_id();
        let Some(entry) = state.entries.get_mut(&key) else {
            return;
        };
        match event {
            ext_foreign_toplevel_handle_v1::Event::Title { title } => entry.title = title,
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => entry.app_id = app_id,
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                entry.identifier = identifier;
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => entry.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<HyprlandToplevelMappingManagerV1, ()> for ToplevelState {
    fn event(
        _: &mut Self,
        _: &HyprlandToplevelMappingManagerV1,
        _: <HyprlandToplevelMappingManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<HyprlandToplevelWindowMappingHandleV1, u32> for ToplevelState {
    fn event(
        state: &mut Self,
        _: &HyprlandToplevelWindowMappingHandleV1,
        event: hyprland_toplevel_window_mapping_handle_v1::Event,
        toplevel_key: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let hyprland_toplevel_window_mapping_handle_v1::Event::WindowAddress {
            address_hi,
            address,
        } = event
        {
            if let Some(entry) = state.entries.get_mut(toplevel_key) {
                let full = (u64::from(address_hi) << 32) | u64::from(address);
                entry.hyprland_address = Some(format!("0x{full:x}"));
            }
        }
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for ToplevelState {
    fn event(
        _: &mut Self,
        _: &ExtForeignToplevelImageCaptureSourceManagerV1,
        _: <ExtForeignToplevelImageCaptureSourceManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCaptureSourceV1, ()> for ToplevelState {
    fn event(
        _: &mut Self,
        _: &ExtImageCaptureSourceV1,
        _: <ExtImageCaptureSourceV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for ToplevelState {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureManagerV1,
        _: ext_image_copy_capture_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for ToplevelState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.buffer_size = (width, height);
            }
            ext_image_copy_capture_session_v1::Event::DmabufDevice { device } => {
                state.dmabuf_device_bytes = device.len();
            }
            ext_image_copy_capture_session_v1::Event::DmabufFormat { format, modifiers } => {
                let mut mods_hex = Vec::new();
                for &arr in modifiers.as_chunks::<8>().0 {
                    let m = u64::from_ne_bytes(arr);
                    mods_hex.push(format!("0x{m:016x}"));
                }
                state.dmabuf_formats.push(DmaBufFormatInfo {
                    fourcc: fourcc_label(format),
                    raw_fourcc: format,
                    modifier_count: mods_hex.len(),
                    modifiers_hex: mods_hex,
                });
            }
            ext_image_copy_capture_session_v1::Event::Done => state.session_done = true,
            ext_image_copy_capture_session_v1::Event::Stopped => state.session_stopped = true,
            _ => {}
        }
    }
}

/// Discovers live Wayland toplevel handles via `ext_foreign_toplevel_list_v1`, maps each to
/// its Hyprland window address via `hyprland_toplevel_mapping_manager_v1` when available,
/// and probes privacy-respecting `ext_foreign_toplevel_image_capture_source_manager_v1`
/// capture constraints for the requested Hyprland window address (if provided).
pub fn probe_toplevel_capture(
    target_hypr_address: Option<&str>,
) -> Result<Vec<ToplevelCaptureProbe>> {
    let conn = Connection::connect_to_env().context("failed to connect to Wayland display")?;
    let (globals, mut queue) =
        registry_queue_init::<ToplevelState>(&conn).context("failed to init Wayland registry")?;
    let qh = queue.handle();

    let list: ExtForeignToplevelListV1 = globals
        .bind(&qh, 1..=1, ())
        .context("compositor lacks ext_foreign_toplevel_list_v1")?;
    let source_mgr: ExtForeignToplevelImageCaptureSourceManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .context("compositor lacks ext_foreign_toplevel_image_capture_source_manager_v1")?;
    let capture_mgr: ExtImageCopyCaptureManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .context("compositor lacks ext_image_copy_capture_manager_v1")?;
    let mapping_mgr: Option<HyprlandToplevelMappingManagerV1> = globals.bind(&qh, 1..=1, ()).ok();

    let mut state = ToplevelState::new();
    queue
        .roundtrip(&mut state)
        .context("roundtrip for foreign toplevel list failed")?;

    let mut mapping_handles = Vec::new();
    if let Some(ref mgr) = mapping_mgr {
        for (&key, entry) in &state.entries {
            if !entry.closed {
                mapping_handles.push(mgr.get_window_for_toplevel(&entry.handle, &qh, key));
            }
        }
        queue
            .roundtrip(&mut state)
            .context("roundtrip for Hyprland toplevel address mapping failed")?;
    }

    let wanted = target_hypr_address.map(|a| a.trim().to_ascii_lowercase());
    let mut keys: Vec<u32> = state.entries.keys().copied().collect();
    keys.sort_unstable();

    let mut probes = Vec::new();
    for key in keys {
        let Some(entry) = state.entries.get(&key) else {
            continue;
        };
        if entry.closed {
            continue;
        }
        if let Some(ref want) = wanted {
            if entry
                .hyprland_address
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
                != Some(want.as_str())
            {
                continue;
            }
        }
        let desc = ToplevelDescriptor {
            identifier: entry.identifier.clone(),
            app_id: entry.app_id.clone(),
            title: entry.title.clone(),
            hyprland_address: entry.hyprland_address.clone(),
        };
        let handle_clone = entry.handle.clone();
        state.reset_session();
        let source = source_mgr.create_source(&handle_clone, &qh, ());
        let session = capture_mgr.create_session(
            &source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &qh,
            (),
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while !state.session_done && !state.session_stopped && Instant::now() < deadline {
            queue
                .roundtrip(&mut state)
                .context("roundtrip for toplevel capture constraints failed")?;
        }
        probes.push(ToplevelCaptureProbe {
            toplevel: desc,
            buffer_size: state.buffer_size,
            dmabuf_device_bytes: state.dmabuf_device_bytes,
            dmabuf_formats: state.dmabuf_formats.clone(),
            stopped: state.session_stopped,
        });
        session.destroy();
        source.destroy();
        let _ = queue.roundtrip(&mut state);
    }

    for mh in mapping_handles {
        mh.destroy();
    }
    if let Some(mgr) = mapping_mgr {
        mgr.destroy();
    }
    list.stop();
    let _ = queue.roundtrip(&mut state);

    if probes.is_empty() && wanted.is_some() {
        bail!("requested Hyprland window address not found in ext_foreign_toplevel_list_v1");
    }
    Ok(probes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_intersection_prefers_tiled_modifier_over_linear() {
        let xr24 = u32::from_le_bytes(*b"XR24");
        let comp = vec![(xr24, vec![DRM_FORMAT_MOD_LINEAR, 0x0100_0000_0000_0001])];
        let enc = vec![(xr24, vec![DRM_FORMAT_MOD_LINEAR, 0x0100_0000_0000_0001])];
        let picked = intersect_dmabuf_formats(&comp, &enc);
        assert_eq!(
            picked,
            Some(NegotiatedDmaBuf {
                fourcc: xr24,
                modifier: 0x0100_0000_0000_0001,
            })
        );
    }

    #[test]
    fn dmabuf_intersection_falls_back_to_linear_and_skips_invalid() {
        let xr24 = u32::from_le_bytes(*b"XR24");
        let comp = vec![(xr24, vec![DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR])];
        let enc = vec![(xr24, vec![DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR])];
        assert_eq!(
            intersect_dmabuf_formats(&comp, &enc),
            Some(NegotiatedDmaBuf {
                fourcc: xr24,
                modifier: DRM_FORMAT_MOD_LINEAR,
            })
        );
    }

    #[test]
    fn fixed_canvas_fit_letterboxes_resized_windows_cleanly() {
        let fit = FixedCanvasFit::compute(1920, 1080, 900, 900);
        assert_eq!(fit.dst_h, 1080);
        assert_eq!(fit.dst_w, 1080);
        assert_eq!(fit.dst_x, 420);
        assert_eq!(fit.dst_y, 0);
    }
}
