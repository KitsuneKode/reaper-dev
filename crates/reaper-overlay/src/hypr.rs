//! Hyprland's request socket, spoken directly (no `hyprctl` fork per query), with `hyprctl`
//! as the fallback when the socket can't be reached.

use serde::Deserialize;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

const SOCKET_TIMEOUT: Duration = Duration::from_millis(400);
/// How long the `hyprctl` fallback may take before it is stopped.
const HYPRCTL_BUDGET: Duration = Duration::from_secs(2);

/// `hyprctl <args>`'s output, or `None` when it fails or takes longer than its budget.
fn hyprctl(args: &[&str]) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut child = Command::new("hyprctl")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let status = crate::freeze_shot::wait_within(&mut child, HYPRCTL_BUDGET).ok()?;
    let out = reader.join().ok()?;
    status.success().then_some(out)
}

fn socket_path() -> Option<PathBuf> {
    let sig = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    let path = runtime.join("hypr").join(sig).join(".socket.sock");
    path.exists().then_some(path)
}

fn via_socket(request: &str) -> Option<Vec<u8>> {
    let mut stream = UnixStream::connect(socket_path()?).ok()?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT)).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    let mut out = Vec::new();
    stream.read_to_end(&mut out).ok()?;
    (!out.is_empty()).then_some(out)
}

/// `hyprctl -j <command>` as raw JSON bytes.
pub fn json_bytes(command: &str) -> Option<Vec<u8>> {
    if let Some(out) = via_socket(&format!("j/{command}")) {
        return Some(out);
    }
    hyprctl(&["-j", command])
}

pub fn json<T: for<'de> Deserialize<'de>>(command: &str) -> Option<T> {
    serde_json::from_slice(&json_bytes(command)?).ok()
}

/// `hyprctl getoption <name> -j` directly over Hyprland's request socket, falling back to `hyprctl`.
pub fn option_json(name: &str) -> Option<serde_json::Value> {
    if let Some(raw) = via_socket(&format!("j/getoption {name}")) {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) {
            return Some(value);
        }
    }
    serde_json::from_slice(&hyprctl(&["getoption", name, "-j"])?).ok()
}

/// A window property as Hyprland applies it now (window rules included), from
/// `hyprctl getprop address:<address> <prop> -j`.
pub fn getprop(address: &str, prop: &str) -> Option<f64> {
    if !is_address(address) || !prop.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    let target = format!("address:{address}");
    let raw = via_socket(&format!("j/getprop {target} {prop}"))
        .or_else(|| hyprctl(&["getprop", &target, prop, "-j"]))?;
    prop_value(&raw, prop)
}

/// The number in a `getprop -j` reply (`{"rounding": 18}`), or a bare number from an older
/// Hyprland.
pub fn prop_value(raw: &[u8], prop: &str) -> Option<f64> {
    match serde_json::from_slice::<serde_json::Value>(raw).ok()? {
        serde_json::Value::Object(map) => map.get(prop)?.as_f64(),
        serde_json::Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// Whether the session is locked: kuwai's lock flag for this Hyprland instance, or
/// Hyprland's own session-lock state.
pub fn session_locked() -> bool {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    if runtime
        .as_deref()
        .is_some_and(|dir| kuwai_lock_flag(dir, &sig).exists())
    {
        return true;
    }
    via_socket("j/locked")
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.get("locked")?.as_bool())
        .unwrap_or(false)
}

/// The file kuwai keeps while its lock screen is up (kuwai-shot reads the same one).
pub fn kuwai_lock_flag(runtime: &std::path::Path, signature: &str) -> PathBuf {
    let sig = if signature.is_empty() {
        "session"
    } else {
        signature
    };
    runtime.join("kuwai").join(format!("locked-{sig}"))
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
pub struct CursorPos {
    pub x: f64,
    pub y: f64,
}

/// The pointer in Hyprland's global layout coordinates. Socket only: at drag rate a fork per
/// sample would cost more than it measures.
pub fn cursor_pos() -> Option<CursorPos> {
    serde_json::from_slice(&via_socket("j/cursorpos")?).ok()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
    #[serde(default)]
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub focused: bool,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub transform: i32,
    #[serde(default)]
    pub reserved: [i32; 4],
}

fn one() -> f64 {
    1.0
}

impl MonitorInfo {
    /// Size in layout (logical) pixels.
    pub fn logical_size(&self) -> (i32, i32) {
        let (w, h) = if self.transform % 2 == 0 {
            (self.width, self.height)
        } else {
            (self.height, self.width)
        };
        let s = if self.scale > 0.0 { self.scale } else { 1.0 };
        (
            (f64::from(w) / s).round() as i32,
            (f64::from(h) / s).round() as i32,
        )
    }

    pub fn logical_rect(&self) -> (i32, i32, i32, i32) {
        let (w, h) = self.logical_size();
        (self.x, self.y, w, h)
    }
}

pub fn monitors() -> Vec<MonitorInfo> {
    json("monitors").unwrap_or_default()
}

/// The island sometimes has no exclusive zone (for example when its bar is tucked).
pub fn has_kuwai_island(connector: &str) -> bool {
    let Some(outputs) = json::<serde_json::Value>("layers") else {
        return false;
    };
    outputs[connector]["levels"]
        .as_object()
        .is_some_and(|levels| {
            levels
                .values()
                .filter_map(serde_json::Value::as_array)
                .flatten()
                .any(|layer| layer["namespace"].as_str() == Some("kuwai-islandbar"))
        })
}

#[derive(Debug, Clone, Deserialize)]
pub struct WindowInfo {
    #[serde(default)]
    pub address: String,
    pub at: [i32; 2],
    pub size: [i32; 2],
    #[serde(default)]
    pub fullscreen: i32,
    #[serde(default)]
    pub monitor: i64,
}

impl WindowInfo {
    pub fn rect(&self) -> (i32, i32, i32, i32) {
        (self.at[0], self.at[1], self.size[0], self.size[1])
    }
}

pub fn active_window() -> Option<WindowInfo> {
    json::<WindowInfo>("activewindow").filter(|w| w.size[0] > 0 && w.size[1] > 0)
}

pub fn window(address: &str) -> Option<WindowInfo> {
    json::<Vec<WindowInfo>>("clients")?
        .into_iter()
        .find(|w| w.address == address)
}

/// One toplevel from `clients`, with what floating it needs.
#[derive(Debug, Clone, Deserialize)]
pub struct ClientInfo {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub pid: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub floating: bool,
    #[serde(default)]
    pub monitor: i64,
}

/// A Hyprland window address as `clients` reports it: `0x` and hex digits, nothing else, so
/// it is safe to place inside a dispatch.
fn is_address(address: &str) -> bool {
    address
        .strip_prefix("0x")
        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What floating this process's window titled `title` needs right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FloatNeed {
    /// Not in the client list yet.
    NotMapped,
    /// Already floating (a window rule did it).
    Floating,
    /// Tiled: float this address on this monitor id.
    Tiled { address: String, monitor: i64 },
}

pub fn float_need(clients: &[ClientInfo], pid: u32, title: &str) -> FloatNeed {
    let mine = |c: &&ClientInfo| c.pid == i64::from(pid) && c.title == title;
    if let Some(c) = clients
        .iter()
        .filter(mine)
        .find(|c| !c.floating && is_address(&c.address))
    {
        return FloatNeed::Tiled {
            address: c.address.clone(),
            monitor: c.monitor,
        };
    }
    if clients.iter().any(|c| mine(&c) && c.floating) {
        FloatNeed::Floating
    } else {
        FloatNeed::NotMapped
    }
}

/// The dispatches that float `address` and centre it at `size` on the monitor at `rect`
/// (layout pixels). Each step comes in Hyprland 0.57's Lua form, then the older form.
pub fn float_steps(
    address: &str,
    (w, h): (i32, i32),
    (mx, my, mw, mh): (i32, i32, i32, i32),
) -> Vec<[String; 2]> {
    let (w, h) = (w.clamp(1, mw.max(1)), h.clamp(1, mh.max(1)));
    let (x, y) = (mx + (mw - w) / 2, my + (mh - h) / 2);
    let target = format!("window = \"address:{address}\"");
    vec![
        [
            format!("hl.dsp.window.float({{ {target}, action = \"enable\" }})"),
            format!("setfloating address:{address}"),
        ],
        [
            format!("hl.dsp.window.resize({{ {target}, x = {w}, y = {h} }})"),
            format!("resizewindowpixel exact {w} {h},address:{address}"),
        ],
        [
            format!("hl.dsp.window.move({{ {target}, x = {x}, y = {y} }})"),
            format!("movewindowpixel exact {x} {y},address:{address}"),
        ],
    ]
}

fn is_ok(reply: &[u8]) -> bool {
    reply.trim_ascii() == b"ok"
}

/// Runs one dispatch; true when Hyprland answered `ok`.
pub fn dispatch(arg: &str) -> bool {
    if let Some(reply) = via_socket(&format!("dispatch {arg}")) {
        return is_ok(&reply);
    }
    hyprctl(&["dispatch", arg]).is_some_and(|out| is_ok(&out))
}

/// Whether the window at `address` floats in `clients`.
fn floats(clients: &[ClientInfo], address: &str) -> bool {
    clients.iter().any(|c| c.address == address && c.floating)
}

/// Floats and centres this process's window titled `title` at `size` when no window rule
/// already floated it. `None` while the window isn't in Hyprland's list yet (try again
/// shortly); `Some(true)` once it floats. The dialect is told by the effect, not by the
/// reply text: a dispatch counts when it answers `ok` or the window floats afterwards.
pub fn float_own_window(title: &str, size: (i32, i32)) -> Option<bool> {
    socket_path()?;
    let clients: Vec<ClientInfo> = json("clients")?;
    let (address, monitor) = match float_need(&clients, std::process::id(), title) {
        FloatNeed::NotMapped => return None,
        FloatNeed::Floating => return Some(true),
        FloatNeed::Tiled { address, monitor } => (address, monitor),
    };
    let rect = monitors()
        .into_iter()
        .find(|m| m.id == monitor)
        .map(|m| m.logical_rect())?;
    let mut steps = float_steps(&address, size, rect).into_iter();
    let first = steps.next()?;
    let floated = || json::<Vec<ClientInfo>>("clients").is_some_and(|c| floats(&c, &address));
    let lua = dispatch(&first[0]) || floated();
    if !lua && !(dispatch(&first[1]) || floated()) {
        eprintln!("reaper-overlay: Hyprland didn't float the annotate window");
        return Some(false);
    }
    let dialect = usize::from(!lua);
    for step in steps {
        dispatch(&step[dialect]);
    }
    Some(true)
}

/// Commands to warp the cursor to `(x, y)` in global layout coordinates:
/// Hyprland 0.57 Lua form first, then pre-0.57 legacy `movecursor`.
pub fn move_cursor_steps(x: i32, y: i32) -> [String; 2] {
    [
        format!("hl.dsp.cursor.move({{ x = {x}, y = {y} }})"),
        format!("movecursor {x} {y}"),
    ]
}

/// Warps Hyprland's cursor to `(x, y)` in global layout coordinates.
pub fn move_cursor(x: i32, y: i32) -> bool {
    let [lua, legacy] = move_cursor_steps(x, y);
    dispatch(&lua) || dispatch(&legacy)
}

/// Toggles Hyprland maximized fullscreen (`mode = "maximized"`, keeping bar/gaps) for this
/// process's floating window titled `title`, because Hyprland ignores GTK's xdg `maximize()`
/// on floating undecorated windows. Returns the new maximized state when Hyprland answered.
pub fn toggle_maximize_own_window(title: &str) -> Option<bool> {
    socket_path()?;
    let clients: Vec<ClientInfo> = json("clients")?;
    let pid = i64::from(std::process::id());
    let win = clients
        .iter()
        .find(|c| c.pid == pid && c.title == title && is_address(&c.address))?;
    let addr = win.address.clone();
    let _ = dispatch(&format!("hl.dsp.focus({{ window = \"address:{addr}\" }})"))
        || dispatch(&format!("focuswindow address:{addr}"));
    let ok =
        dispatch("hl.dsp.window.fullscreen({ mode = \"maximized\" })") || dispatch("fullscreen 1");
    if !ok {
        return None;
    }
    let now_full = window(&addr).is_some_and(|w| w.fullscreen != 0);
    Some(now_full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn getprop_replies_parse_in_both_shapes() {
        assert_eq!(prop_value(br#"{"rounding": 18}"#, "rounding"), Some(18.0));
        assert_eq!(
            prop_value(br#"{"rounding_power": 4.000000}"#, "rounding_power"),
            Some(4.0)
        );
        assert_eq!(prop_value(b"12", "rounding"), Some(12.0));
        assert_eq!(prop_value(br#"{"other": 1}"#, "rounding"), None);
        assert_eq!(prop_value(b"no such window", "rounding"), None);
        assert_eq!(getprop("not an address", "rounding"), None);
        assert_eq!(getprop("0x1", "rounding; rm"), None);
    }

    #[test]
    fn the_lock_flag_is_kuwais() {
        let runtime = std::path::Path::new("/run/user/1000");
        assert_eq!(
            kuwai_lock_flag(runtime, "abc_123"),
            PathBuf::from("/run/user/1000/kuwai/locked-abc_123")
        );
        assert_eq!(
            kuwai_lock_flag(runtime, ""),
            PathBuf::from("/run/user/1000/kuwai/locked-session")
        );
    }

    #[test]
    fn a_tiled_annotate_window_is_found_floated_and_centred() {
        let client = |address: &str, pid, title: &str, floating| ClientInfo {
            address: address.into(),
            pid,
            title: title.into(),
            floating,
            monitor: 1,
        };
        let title = "Reaper Quick Annotate";
        assert_eq!(float_need(&[], 7, title), FloatNeed::NotMapped);
        let others = [
            client("0xaa", 8, title, false),
            client("0xbb", 7, "Reaper Pill", false),
        ];
        assert_eq!(float_need(&others, 7, title), FloatNeed::NotMapped);
        assert_eq!(
            float_need(&[client("0xcc", 7, title, true)], 7, title),
            FloatNeed::Floating
        );
        assert_eq!(
            float_need(
                &[
                    client("0xcc", 7, title, true),
                    client("0x5d1f", 7, title, false)
                ],
                7,
                title
            ),
            FloatNeed::Tiled {
                address: "0x5d1f".into(),
                monitor: 1
            }
        );
        let hostile = client("0x1\" })", 7, title, false);
        assert_eq!(
            float_need(&[hostile], 7, title),
            FloatNeed::NotMapped,
            "an address that isn't plain hex never reaches a dispatch"
        );

        let steps = float_steps("0x5d1f", (1000, 600), (1920, 0, 2560, 1440));
        assert_eq!(steps.len(), 3);
        assert_eq!(
            steps[0][0],
            "hl.dsp.window.float({ window = \"address:0x5d1f\", action = \"enable\" })"
        );
        assert_eq!(steps[0][1], "setfloating address:0x5d1f");
        assert_eq!(
            steps[1][1],
            "resizewindowpixel exact 1000 600,address:0x5d1f"
        );
        assert_eq!(
            steps[2][0],
            "hl.dsp.window.move({ window = \"address:0x5d1f\", x = 2700, y = 420 })"
        );
        let big = float_steps("0x1", (5000, 3000), (0, 0, 1920, 1080));
        assert_eq!(
            big[2][1], "movewindowpixel exact 0 0,address:0x1",
            "clamped"
        );
        assert!(is_ok(b"ok\n") && !is_ok(b"Invalid dispatcher"));
        let after = [
            client("0x5d1f", 7, title, true),
            client("0xaa", 8, title, false),
        ];
        assert!(floats(&after, "0x5d1f"), "the float took effect");
        assert!(!floats(&after, "0xaa") && !floats(&after, "0x9"));
    }

    #[test]
    fn logical_size_honours_scale_and_rotation() {
        let m = MonitorInfo {
            id: 0,
            name: "DP-1".into(),
            focused: true,
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            scale: 1.25,
            transform: 0,
            reserved: [0; 4],
        };
        assert_eq!(m.logical_size(), (2048, 1152));
        let r = MonitorInfo { transform: 1, ..m };
        assert_eq!(r.logical_size(), (1152, 2048));
        let parsed: MonitorInfo = serde_json::from_str(
            r#"{"name":"HDMI-A-1","x":2048,"y":0,"width":1920,"height":1080}"#,
        )
        .unwrap_or(MonitorInfo {
            id: -1,
            name: String::new(),
            focused: false,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            scale: 0.0,
            transform: 0,
            reserved: [0; 4],
        });
        assert_eq!(parsed.logical_rect(), (2048, 0, 1920, 1080));
    }

    #[test]
    fn move_cursor_formats_lua_and_legacy_dispatches() {
        let [lua, legacy] = move_cursor_steps(960, 880);
        assert_eq!(lua, "hl.dsp.cursor.move({ x = 960, y = 880 })");
        assert_eq!(legacy, "movecursor 960 880");
    }
}
