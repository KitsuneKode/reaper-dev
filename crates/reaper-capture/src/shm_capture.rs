use anyhow::{bail, Context, Result};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

#[derive(Debug, Clone)]
pub struct CapturedRgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

struct OutputEntry {
    output: wl_output::WlOutput,
    name: Option<String>,
}

struct CaptureState {
    globals: Vec<Global>,
    outputs: HashMap<u32, OutputEntry>,
    buffer_size: (u32, u32),
    shm_formats: Vec<wl_shm::Format>,
    session_done: bool,
    session_stopped: bool,
    frame_ready: bool,
    frame_failed: Option<String>,
    transform: wl_output::Transform,
    synced: u32,
}

impl Dispatch<wl_callback::WlCallback, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = state.synced.wrapping_add(1);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => state.globals.push(Global {
                name,
                interface,
                version,
            }),
            wl_registry::Event::GlobalRemove { name } => {
                state.globals.retain(|g| g.name != name);
            }
            _ => {}
        }
    }
}

/// One `wl_registry.global` the compositor announced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Global {
    name: u32,
    interface: String,
    version: u32,
}

/// The newest announced `interface` global, capped at `max_version`, as `(name, version)`.
fn find_global(globals: &[Global], interface: &str, max_version: u32) -> Option<(u32, u32)> {
    globals
        .iter()
        .filter(|g| g.interface == interface)
        .max_by_key(|g| g.name)
        .map(|g| (g.name, g.version.min(max_version)))
}

fn bind_global<I>(
    registry: &wl_registry::WlRegistry,
    globals: &[Global],
    qh: &QueueHandle<CaptureState>,
) -> Result<I>
where
    I: Proxy + 'static,
    CaptureState: Dispatch<I, ()>,
{
    let interface = I::interface().name;
    let (name, version) = find_global(globals, interface, 1)
        .with_context(|| format!("compositor has no {interface}"))?;
    Ok(registry.bind::<I, (), CaptureState>(name, version, qh, ()))
}

impl Dispatch<wl_output::WlOutput, u32> for CaptureState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(entry) = state.outputs.get_mut(global_name) {
                entry.name = Some(name);
            }
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &ExtOutputImageCaptureSourceManagerV1,
        _: <ExtOutputImageCaptureSourceManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCaptureSourceV1, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &ExtImageCaptureSourceV1,
        _: <ExtImageCaptureSourceV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for CaptureState {
    fn event(
        _: &mut Self,
        _: &ExtImageCopyCaptureManagerV1,
        _: <ExtImageCopyCaptureManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for CaptureState {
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
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => {
                state.shm_formats.push(fmt);
            }
            ext_image_copy_capture_session_v1::Event::Done => {
                state.session_done = true;
            }
            ext_image_copy_capture_session_v1::Event::Stopped => {
                state.session_stopped = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Transform {
                transform: WEnum::Value(t),
            } => {
                state.transform = t;
            }
            ext_image_copy_capture_frame_v1::Event::Ready => {
                state.frame_ready = true;
            }
            ext_image_copy_capture_frame_v1::Event::Failed { reason } => {
                state.frame_failed = Some(format!("{reason:?}"));
            }
            _ => {}
        }
    }
}

fn pick_shm_format(supported: &[wl_shm::Format]) -> Option<wl_shm::Format> {
    let preferred = [
        wl_shm::Format::Xrgb8888,
        wl_shm::Format::Argb8888,
        wl_shm::Format::Xbgr8888,
        wl_shm::Format::Abgr8888,
        wl_shm::Format::Xrgb2101010,
        wl_shm::Format::Argb2101010,
        wl_shm::Format::Xbgr2101010,
        wl_shm::Format::Abgr2101010,
    ];
    preferred.into_iter().find(|cand| supported.contains(cand))
}

fn create_shm_file(byte_len: usize) -> Result<fs::File> {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = base.join(format!(".reaper-shm-{pid}-{nanos}"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("create shm backing file {}", path.display()))?;
    let _ = fs::remove_file(&path);
    file.set_len(byte_len as u64)
        .context("size shm backing file")?;
    Ok(file)
}

#[inline]
fn ten_to_eight(v: u32) -> u8 {
    (((v & 0x3ff) * 255 + 511) / 1023) as u8
}

#[inline]
fn two_to_eight(v: u32) -> u8 {
    ((v & 0x3) * 85) as u8
}

/// Converts raw Wayland SHM little-endian 32-bit pixels into RGBA8, keeping the alpha the
/// compositor wrote (2-bit alpha of the 10-bit formats is widened, never forced opaque).
pub fn convert_shm_to_rgba(raw: &[u8], format: wl_shm::Format) -> Result<Vec<u8>> {
    let mut out = vec![0u8; raw.len()];
    let (src_chunks, _) = raw.as_chunks::<4>();
    let (dst_chunks, _) = out.as_chunks_mut::<4>();
    let pairs = src_chunks.iter().zip(dst_chunks.iter_mut());
    match format {
        wl_shm::Format::Xrgb8888 => pairs.for_each(|(s, d)| *d = [s[2], s[1], s[0], 255]),
        wl_shm::Format::Argb8888 => pairs.for_each(|(s, d)| *d = [s[2], s[1], s[0], s[3]]),
        wl_shm::Format::Xbgr8888 => pairs.for_each(|(s, d)| *d = [s[0], s[1], s[2], 255]),
        wl_shm::Format::Abgr8888 => pairs.for_each(|(s, d)| *d = *s),
        wl_shm::Format::Xrgb2101010 | wl_shm::Format::Argb2101010 => {
            let alpha = format == wl_shm::Format::Argb2101010;
            for (s, d) in pairs {
                let word = u32::from_le_bytes(*s);
                let a = if alpha { two_to_eight(word >> 30) } else { 255 };
                *d = [
                    ten_to_eight(word >> 20),
                    ten_to_eight(word >> 10),
                    ten_to_eight(word),
                    a,
                ];
            }
        }
        wl_shm::Format::Xbgr2101010 | wl_shm::Format::Abgr2101010 => {
            let alpha = format == wl_shm::Format::Abgr2101010;
            for (s, d) in pairs {
                let word = u32::from_le_bytes(*s);
                let a = if alpha { two_to_eight(word >> 30) } else { 255 };
                *d = [
                    ten_to_eight(word),
                    ten_to_eight(word >> 10),
                    ten_to_eight(word >> 20),
                    a,
                ];
            }
        }
        other => bail!("unsupported Wayland SHM pixel format: {other:?}"),
    }
    Ok(out)
}

/// The transform that undoes `t`. Rotations invert by angle; every flipped variant is a
/// reflection and so its own inverse.
pub fn inverse_transform(t: wl_output::Transform) -> wl_output::Transform {
    match t {
        wl_output::Transform::_90 => wl_output::Transform::_270,
        wl_output::Transform::_270 => wl_output::Transform::_90,
        other => other,
    }
}

/// Size of a `w`×`h` image after `t`.
pub fn transformed_size(t: wl_output::Transform, w: u32, h: u32) -> (u32, u32) {
    match t {
        wl_output::Transform::_90
        | wl_output::Transform::_270
        | wl_output::Transform::Flipped90
        | wl_output::Transform::Flipped270 => (h, w),
        _ => (w, h),
    }
}

/// Applies `wl_output::Transform` `t` to a tightly packed RGBA8 `w`×`h` image, as Wayland
/// defines it on a y-down buffer: rotations are counter-clockwise and a flipped variant
/// mirrors around the vertical axis first, then rotates.
pub fn apply_transform(pixels: &[u8], w: u32, h: u32, t: wl_output::Transform) -> Vec<u8> {
    if t == wl_output::Transform::Normal || w == 0 || h == 0 {
        return pixels.to_vec();
    }
    let (ow, oh) = transformed_size(t, w, h);
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = (ow as usize, oh as usize);
    let mut out = vec![0u8; ow * oh * 4];
    let src = pixels.as_chunks::<4>().0;
    let dst = out.as_chunks_mut::<4>().0;
    if src.len() < w * h {
        return out;
    }
    for dy in 0..oh {
        for dx in 0..ow {
            let (sx, sy) = match t {
                wl_output::Transform::_90 => (w - 1 - dy, dx),
                wl_output::Transform::_180 => (w - 1 - dx, h - 1 - dy),
                wl_output::Transform::_270 => (dy, h - 1 - dx),
                wl_output::Transform::Flipped => (w - 1 - dx, dy),
                wl_output::Transform::Flipped90 => (dy, dx),
                wl_output::Transform::Flipped180 => (dx, h - 1 - dy),
                wl_output::Transform::Flipped270 => (w - 1 - dy, h - 1 - dx),
                _ => (dx, dy),
            };
            dst[dy * ow + dx] = src[sy * w + sx];
        }
    }
    out
}

/// Turns a captured buffer that carries `t` back into the upright image the user sees.
pub fn upright(pixels: &[u8], w: u32, h: u32, t: wl_output::Transform) -> (u32, u32, Vec<u8>) {
    let inv = inverse_transform(t);
    let (ow, oh) = transformed_size(inv, w, h);
    (ow, oh, apply_transform(pixels, w, h, inv))
}

/// Drives `queue` until `done(state)` holds or `deadline` passes.
/// Uses kernel `poll(2)` on the Wayland socket fd with the exact remaining deadline so
/// frames wake up in sub-millisecond time without busy-waiting and can never hang past `deadline`.
fn dispatch_until(
    conn: &Connection,
    queue: &mut EventQueue<CaptureState>,
    state: &mut CaptureState,
    deadline: Instant,
    what: &str,
    done: impl Fn(&CaptureState) -> bool,
) -> Result<()> {
    loop {
        queue
            .dispatch_pending(state)
            .context("dispatch Wayland events")?;
        if done(state) {
            return Ok(());
        }
        let want_out = match conn.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => true,
            Err(e) => bail!("flush Wayland requests: {e}"),
        };
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let now = Instant::now();
        if now >= deadline {
            drop(guard);
            bail!("Wayland capture timed out waiting for {what}");
        }
        let remaining = deadline.saturating_duration_since(now);
        let ts = Timespec::try_from(remaining).unwrap_or(Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        });
        let fd = guard.connection_fd();
        let events = if want_out {
            PollFlags::IN | PollFlags::OUT
        } else {
            PollFlags::IN
        };
        let mut fds = [PollFd::new(&fd, events)];
        match poll(&mut fds, Some(&ts)) {
            Ok(0) => {
                drop(guard);
                bail!("Wayland capture timed out waiting for {what}");
            }
            Ok(_) => {
                let revents = fds[0].revents();
                if revents.contains(PollFlags::IN) {
                    match guard.read() {
                        Ok(_) => {}
                        Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(e) => bail!("read Wayland events: {e}"),
                    }
                } else {
                    drop(guard);
                    if revents.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
                        bail!("Wayland socket closed while waiting for {what}");
                    }
                }
            }
            Err(rustix::io::Errno::INTR) => {
                drop(guard);
            }
            Err(e) => {
                drop(guard);
                bail!("poll Wayland socket while waiting for {what}: {e}");
            }
        }
    }
}

/// A `wl_display.sync` round trip that gives up at `deadline`.
fn sync(
    conn: &Connection,
    queue: &mut EventQueue<CaptureState>,
    state: &mut CaptureState,
    deadline: Instant,
    what: &str,
) -> Result<()> {
    let target = state.synced.wrapping_add(1);
    conn.display().sync(&queue.handle(), ());
    dispatch_until(conn, queue, state, deadline, what, |s| s.synced == target)
}

/// Captures a single native 1:1 physical frame directly from Hyprland/Wayland via
/// `ext_image_copy_capture_v1` + `wl_shm` without forking `grim` or touching disk PNGs.
/// The result is upright (the frame's transform is undone). Gives up after `timeout`.
pub fn capture_output_rgba_within(
    output_name: &str,
    include_cursor: bool,
    timeout: Duration,
) -> Result<CapturedRgba> {
    let deadline = Instant::now() + timeout;
    let conn = Connection::connect_to_env().context("connect Wayland display")?;
    let mut queue = conn.new_event_queue::<CaptureState>();
    let qh = queue.handle();

    let mut state = CaptureState {
        globals: Vec::new(),
        outputs: HashMap::new(),
        buffer_size: (0, 0),
        shm_formats: Vec::new(),
        session_done: false,
        session_stopped: false,
        frame_ready: false,
        frame_failed: None,
        transform: wl_output::Transform::Normal,
        synced: 0,
    };

    // Not `registry_queue_init`: its round trip blocks with no deadline, and a compositor
    // that never answers would wedge every later capture behind it.
    let registry = conn.display().get_registry(&qh, ());
    sync(&conn, &mut queue, &mut state, deadline, "the registry")?;

    let announced = state.globals.clone();
    for g in announced.iter().filter(|g| g.interface == "wl_output") {
        let out: wl_output::WlOutput = registry.bind(g.name, g.version.min(4), &qh, g.name);
        state.outputs.insert(
            g.name,
            OutputEntry {
                output: out,
                name: None,
            },
        );
    }
    sync(&conn, &mut queue, &mut state, deadline, "output names")?;

    let target_output = state
        .outputs
        .values()
        .find(|e| e.name.as_deref() == Some(output_name))
        .map(|e| e.output.clone())
        .with_context(|| format!("Wayland output '{output_name}' not found"))?;

    let shm: wl_shm::WlShm = bind_global(&registry, &announced, &qh)?;
    let capture_mgr: ExtImageCopyCaptureManagerV1 = bind_global(&registry, &announced, &qh)?;
    let source_mgr: ExtOutputImageCaptureSourceManagerV1 = bind_global(&registry, &announced, &qh)?;

    let source = source_mgr.create_source(&target_output, &qh, ());
    let opts = if include_cursor {
        ext_image_copy_capture_manager_v1::Options::PaintCursors
    } else {
        ext_image_copy_capture_manager_v1::Options::empty()
    };
    let session = capture_mgr.create_session(&source, opts, &qh, ());
    let teardown = |session: &ExtImageCopyCaptureSessionV1, source: &ExtImageCaptureSourceV1| {
        session.destroy();
        source.destroy();
        let _ = conn.flush();
    };

    let constraints = dispatch_until(
        &conn,
        &mut queue,
        &mut state,
        deadline,
        "buffer constraints",
        |s| s.session_done || s.session_stopped,
    );
    if let Err(error) = constraints {
        teardown(&session, &source);
        return Err(error);
    }
    if state.session_stopped || state.buffer_size.0 == 0 || state.buffer_size.1 == 0 {
        teardown(&session, &source);
        bail!("Wayland capture session stopped or reported empty buffer");
    }

    let (width, height) = state.buffer_size;
    let Some(format) = pick_shm_format(&state.shm_formats) else {
        teardown(&session, &source);
        bail!("no supported SHM pixel format in {:?}", state.shm_formats);
    };

    let stride = width.checked_mul(4).context("capture stride overflow")?;
    let byte_len = (stride as usize)
        .checked_mul(height as usize)
        .context("capture buffer size overflow")?;
    let mut file = create_shm_file(byte_len)?;
    let pool = shm.create_pool(file.as_fd(), i32::try_from(byte_len)?, &qh, ());
    let buffer = pool.create_buffer(
        0,
        i32::try_from(width)?,
        i32::try_from(height)?,
        i32::try_from(stride)?,
        format,
        &qh,
        (),
    );

    let frame = session.create_frame(&qh, ());
    frame.attach_buffer(&buffer);
    frame.damage_buffer(0, 0, i32::try_from(width)?, i32::try_from(height)?);
    frame.capture();

    let captured = dispatch_until(&conn, &mut queue, &mut state, deadline, "the frame", |s| {
        s.frame_ready || s.frame_failed.is_some() || s.session_stopped
    });

    frame.destroy();
    buffer.destroy();
    pool.destroy();
    teardown(&session, &source);

    captured?;
    if let Some(reason) = state.frame_failed {
        bail!("Wayland capture frame failed: {reason}");
    }
    if state.session_stopped && !state.frame_ready {
        bail!("Wayland capture session stopped before frame arrived");
    }

    let mut raw = vec![0u8; byte_len];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut raw)?;
    let rgba = convert_shm_to_rgba(&raw, format)?;
    let (width, height, pixels) = upright(&rgba, width, height, state.transform);
    Ok(CapturedRgba {
        width,
        height,
        pixels,
    })
}

/// Returns `true` when an error from [`capture_output_rgba_within`] means the compositor
/// does not advertise `ext_image_copy_capture_v1` (or lacks a usable SHM pixel format), so
/// falling back to `grim` makes sense. Timeouts and compositor-stopped sessions (such as
/// a pending or denied Hyprland permission prompt) return `false` so callers do not race
/// `grim` over an active permission dialog.
pub fn is_protocol_unsupported(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("compositor has no ext_image_copy_capture_manager_v1")
        || msg.contains("compositor has no ext_output_image_capture_source_manager_v1")
        || msg.contains("no supported SHM pixel format")
}

/// [`capture_output_rgba_within`] with a 2 s budget.
pub fn capture_output_rgba(output_name: &str, include_cursor: bool) -> Result<CapturedRgba> {
    capture_output_rgba_within(output_name, include_cursor, Duration::from_secs(2))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [wl_output::Transform; 8] = [
        wl_output::Transform::Normal,
        wl_output::Transform::_90,
        wl_output::Transform::_180,
        wl_output::Transform::_270,
        wl_output::Transform::Flipped,
        wl_output::Transform::Flipped90,
        wl_output::Transform::Flipped180,
        wl_output::Transform::Flipped270,
    ];

    /// A 3×2 image whose pixel at (x, y) is tagged `[x, y, 10 * y + x, 255]`.
    fn tagged(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                out.extend_from_slice(&[x as u8, y as u8, (10 * y + x) as u8, 255]);
            }
        }
        out
    }

    fn tag(img: &[u8], w: u32, x: u32, y: u32) -> u8 {
        img[((y * w + x) * 4 + 2) as usize]
    }

    #[test]
    fn converts_xrgb8888_and_10bit_formats_to_rgba8() -> Result<()> {
        let xrgb = [10u8, 120, 240, 0];
        assert_eq!(
            convert_shm_to_rgba(&xrgb, wl_shm::Format::Xrgb8888)?,
            vec![240, 120, 10, 255]
        );
        let word: u32 = (1023 << 20) | (512 << 10);
        let rgba = convert_shm_to_rgba(&word.to_le_bytes(), wl_shm::Format::Xrgb2101010)?;
        assert_eq!(rgba[0], 255);
        assert!((127..=128).contains(&rgba[1]));
        assert_eq!(rgba[2], 0);
        assert_eq!(rgba[3], 255);
        Ok(())
    }

    #[test]
    fn ten_bit_formats_decode_their_two_bit_alpha() -> Result<()> {
        for (a2, want) in [(0u32, 0u8), (1, 85), (2, 170), (3, 255)] {
            let word = (a2 << 30) | (1023 << 20);
            let argb = convert_shm_to_rgba(&word.to_le_bytes(), wl_shm::Format::Argb2101010)?;
            assert_eq!(argb[3], want, "ARGB2101010 alpha {a2}");
            assert_eq!(argb[0], 255, "red stays in the high field");
            let abgr = convert_shm_to_rgba(&word.to_le_bytes(), wl_shm::Format::Abgr2101010)?;
            assert_eq!(abgr[3], want, "ABGR2101010 alpha {a2}");
            assert_eq!(abgr[2], 255, "blue in the high field for ABGR");
            let x = convert_shm_to_rgba(&word.to_le_bytes(), wl_shm::Format::Xrgb2101010)?;
            assert_eq!(x[3], 255, "X formats are opaque whatever the padding says");
        }
        assert!(convert_shm_to_rgba(&[0; 4], wl_shm::Format::Rgb565).is_err());
        Ok(())
    }

    #[test]
    fn all_eight_transforms_have_the_right_size_and_pixel_order() {
        use wl_output::Transform as T;
        let (w, h) = (3u32, 2u32);
        let img = tagged(w, h);
        // Expected top-left and top-right source tags of each transformed image.
        let corners = [
            (T::Normal, (3, 2), [0, 2]),
            (T::_90, (2, 3), [2, 12]),
            (T::_180, (3, 2), [12, 10]),
            (T::_270, (2, 3), [10, 0]),
            (T::Flipped, (3, 2), [2, 0]),
            (T::Flipped90, (2, 3), [0, 10]),
            (T::Flipped180, (3, 2), [10, 12]),
            (T::Flipped270, (2, 3), [12, 2]),
        ];
        for (t, size, [tl, tr]) in corners {
            assert_eq!(transformed_size(t, w, h), size, "{t:?} size");
            let out = apply_transform(&img, w, h, t);
            assert_eq!(out.len(), img.len(), "{t:?} keeps every pixel");
            assert_eq!(tag(&out, size.0, 0, 0), tl, "{t:?} top-left");
            assert_eq!(tag(&out, size.0, size.0 - 1, 0), tr, "{t:?} top-right");
            let mut seen: Vec<u8> = out.chunks(4).map(|p| p[2]).collect();
            seen.sort_unstable();
            assert_eq!(seen, [0, 1, 2, 10, 11, 12], "{t:?} is a permutation");
        }
    }

    #[test]
    fn globals_are_found_by_interface_with_a_capped_version() {
        let g = |name, interface: &str, version| Global {
            name,
            interface: interface.into(),
            version,
        };
        let globals = [
            g(1, "wl_shm", 2),
            g(4, "wl_output", 4),
            g(7, "ext_image_copy_capture_manager_v1", 1),
            g(9, "wl_output", 4),
        ];
        assert_eq!(find_global(&globals, "wl_shm", 1), Some((1, 1)));
        assert_eq!(
            find_global(&globals, "ext_image_copy_capture_manager_v1", 3),
            Some((7, 1))
        );
        assert_eq!(find_global(&globals, "wl_output", 4), Some((9, 4)));
        assert_eq!(
            find_global(&globals, "ext_output_image_capture_source_manager_v1", 1),
            None
        );
    }

    #[test]
    fn upright_undoes_every_transform_exactly() {
        let (w, h) = (5u32, 3u32);
        let img = tagged(w, h);
        for t in ALL {
            let (tw, th) = transformed_size(t, w, h);
            let buffer = apply_transform(&img, w, h, t);
            let (uw, uh, back) = upright(&buffer, tw, th, t);
            assert_eq!((uw, uh), (w, h), "{t:?} size round trip");
            assert_eq!(back, img, "{t:?} pixels round trip");
            assert_eq!(
                inverse_transform(inverse_transform(t)),
                t,
                "{t:?} involution"
            );
        }
    }
}
