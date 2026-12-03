use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn to_slurp_geometry(self) -> String {
        format!(
            "{},{} {}x{}",
            self.x,
            self.y,
            self.width.max(1),
            self.height.max(1)
        )
    }

    pub fn contains(self, px: f64, py: f64) -> bool {
        px >= self.x as f64
            && py >= self.y as f64
            && px <= (self.x + self.width) as f64
            && py <= (self.y + self.height) as f64
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HyprMonitor {
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    pub scale: f64,
    #[serde(default)]
    pub transform: i32,
    #[serde(rename = "refreshRate")]
    pub refresh_rate: f64,
    pub focused: bool,
    #[serde(default, rename = "hardwareCursorsInUse")]
    pub hardware_cursors_in_use: Option<bool>,
}

impl HyprMonitor {
    pub fn logical_rect(&self) -> Rect {
        let scale = if self.scale.is_finite() && self.scale > 0.1 {
            self.scale
        } else {
            1.0
        };
        let (pw, ph) = if self.transform % 2 != 0 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        Rect {
            x: self.x,
            y: self.y,
            width: ((pw as f64) / scale).round().max(1.0) as i32,
            height: ((ph as f64) / scale).round().max(1.0) as i32,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HyprClient {
    pub address: String,
    pub class: String,
    pub title: String,
    pub at: [i32; 2],
    pub size: [i32; 2],
    #[serde(default)]
    pub mapped: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub floating: bool,
}

impl HyprClient {
    pub fn rect(&self) -> Rect {
        Rect {
            x: self.at[0],
            y: self.at[1],
            width: self.size[0],
            height: self.size[1],
        }
    }
}

pub fn hypr_request_socket() -> Option<PathBuf> {
    let rt = std::env::var("XDG_RUNTIME_DIR").ok()?;
    if let Ok(sig) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let p = PathBuf::from(&rt)
            .join("hypr")
            .join(sig)
            .join(".socket.sock");
        if p.exists() {
            return Some(p);
        }
    }
    let hypr_dir = PathBuf::from(rt).join("hypr");
    let entries = std::fs::read_dir(hypr_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let sock = entry.path().join(".socket.sock");
        if sock.exists() {
            let mtime = std::fs::metadata(&sock)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, sock));
            }
        }
    }
    best.map(|(_, p)| p)
}

pub fn hypr_ipc_command(cmd: &str) -> Option<String> {
    let sock = hypr_request_socket()?;
    let mut stream = UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(80)));
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    Some(buf)
}

pub fn list_monitors() -> Vec<HyprMonitor> {
    if let Some(raw) = hypr_ipc_command("j/monitors") {
        if let Ok(mons) = serde_json::from_str::<Vec<HyprMonitor>>(&raw) {
            return mons;
        }
    }
    let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

pub fn focused_monitor() -> Option<HyprMonitor> {
    let mons = list_monitors();
    mons.iter()
        .find(|m| m.focused)
        .cloned()
        .or_else(|| mons.into_iter().next())
}

pub fn list_clients() -> Vec<HyprClient> {
    if let Some(raw) = hypr_ipc_command("j/clients") {
        if let Ok(clients) = serde_json::from_str::<Vec<HyprClient>>(&raw) {
            return clients;
        }
    }
    let Ok(out) = Command::new("hyprctl").args(["clients", "-j"]).output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

pub fn list_visible_windows() -> Vec<HyprClient> {
    list_clients()
        .into_iter()
        .filter(|c| {
            c.mapped && !c.hidden && c.size[0] > 40 && c.size[1] > 40 && !c.class.is_empty()
        })
        .collect()
}

pub fn find_window_by_address(address: &str) -> Option<HyprClient> {
    list_clients().into_iter().find(|c| c.address == address)
}

pub fn active_window() -> Option<HyprClient> {
    if let Some(raw) = hypr_ipc_command("j/activewindow") {
        if let Ok(client) = serde_json::from_str::<HyprClient>(&raw) {
            if !client.address.is_empty() && client.size[0] > 0 && client.size[1] > 0 {
                return Some(client);
            }
        }
    }
    let Ok(out) = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
    else {
        return None;
    };
    if !out.status.success() {
        return None;
    }
    let client: HyprClient = serde_json::from_slice(&out.stdout).ok()?;
    if client.address.is_empty() || client.size[0] <= 0 || client.size[1] <= 0 {
        return None;
    }
    Some(client)
}

pub fn get_option_json(name: &str) -> Option<serde_json::Value> {
    if let Some(raw) = hypr_ipc_command(&format!("j/getoption {name}")) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            return Some(value);
        }
    }
    let out = Command::new("hyprctl")
        .args(["getoption", name, "-j"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

pub fn cursor_position() -> Option<(f64, f64)> {
    if let Some(raw) = hypr_ipc_command("cursorpos") {
        if let Some(pos) = parse_cursorpos(&raw) {
            return Some(pos);
        }
    }
    let Ok(out) = Command::new("hyprctl").arg("cursorpos").output() else {
        return None;
    };
    if !out.status.success() {
        return None;
    }
    parse_cursorpos(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_cursorpos(raw: &str) -> Option<(f64, f64)> {
    let (xs, ys) = raw.trim().split_once(',')?;
    let x = xs.trim().parse::<f64>().ok()?;
    let y = ys.trim().parse::<f64>().ok()?;
    Some((x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_logical_rect_accounts_for_fractional_scale_and_rotation() {
        let edp = HyprMonitor {
            name: "eDP-1".into(),
            width: 2560,
            height: 1600,
            x: 0,
            y: 0,
            scale: 1.333333,
            transform: 0,
            refresh_rate: 165.0,
            focused: true,
            hardware_cursors_in_use: None,
        };
        let r = edp.logical_rect();
        assert_eq!(
            r,
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1200
            }
        );

        let portrait = HyprMonitor {
            name: "DP-2".into(),
            width: 2560,
            height: 1440,
            x: 1920,
            y: 0,
            scale: 1.0,
            transform: 1,
            refresh_rate: 60.0,
            focused: false,
            hardware_cursors_in_use: None,
        };
        let pr = portrait.logical_rect();
        assert_eq!(
            pr,
            Rect {
                x: 1920,
                y: 0,
                width: 1440,
                height: 2560
            }
        );
    }
}
