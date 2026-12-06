# Reaper

Native screen-recording, screenshot annotation, and video-editing studio for Linux and Hyprland.

[![Watch the Reaper demo](https://img.youtube.com/vi/UCUYPITcQ_k/hqdefault.jpg)](https://youtu.be/UCUYPITcQ_k)

**[Watch the demo](https://youtu.be/UCUYPITcQ_k)** — recorded on Hyprland, rendered through Reaper's 10-bit Vulkan compositor, and edited by an agent over MCP.

Linux creators and engineers have had to glue together five disconnected tools (`grim`, `slurp`, `satty`, `gpu-screen-recorder`, `kdenlive`/`ffmpeg`) and still missed smooth cursor rendering, click-triggered auto-zooms, automatic silence removal, local captions, vertical reframing, and a capture pill that hides itself during recordings. Reaper replaces that chain with one native Wayland studio.

## Highlights

| Capability | Measured / Spec | Notes |
| --- | --- | --- |
| **GPU Compositor** | **10-bit Vulkan / wgpu** | 3D perspective (`pitch`/`yaw`/`roll`), optical DoF, 24 fps film grain, 16-tap motion blur |
| **Cursor Telemetry** | **60 Hz Hyprland IPC** | Fractional-scale & rotation aware; 4 SDF vector shapes with velocity blur |
| **Quick Annotate** | **Excalidraw keys + `Shift+B`** | Single-key tools, `Space`-pan, one-click Tesseract Auto-Redact Secrets |
| **Webcam AI Cutout** | **Local ONNX (`reaper-segment`)** | VP9+alpha matting into `bg_mode: "cutout"` — zero cloud uploads |
| **HTML / Canvas Capture** | **60 fps (`reaper-capture-url`)** | Deterministic virtual-clock capture straight into 3D camera + DoF + grain |
| **Agent Automation** | **MCP + Local HTTP API** | `reaper mcp` & `reaper agent` edit, silence-cut, and export end-to-end |
| **Automated Suite** | **580+ tests** | Rust (`reaper-core`, `reaper-render`, `reaper-overlay`, `reaper-capture`) + Bun TS |

## The Demo, as a Conversation

[The demo](https://youtu.be/UCUYPITcQ_k) is structured as a two-voice exchange between a skeptic who has sat through a hundred launch videos and a builder letting the footage answer. Everything below happened during the cut:

> **"Wait — you didn't edit this?"**\
> *"Not by hand."*
>
> *"That take had fifty-six seconds of dead air."*\
> **"Had?"**\
> *"Had. Auto-cut. Nobody scrubbed a timeline."*
>
> **"You keyframed those zooms?"**\
> *"Click telemetry. Nobody dragged a keyframe."*
>
> **"Those captions — hitting a cloud API?"**\
> *"Whisper, running locally. Nothing leaves the machine."*
>
> **"Vertical's a whole separate re-edit."**\
> *"Same take. The crop follows the cursor. Nobody reframed it."*
>
> **"Hang on. You keep saying nobody."**\
> *"Nobody human. An agent cut this footage — through Reaper's own MCP server."*
>
> **"So Reaper edited its own demo."**\
> *"Every cut."*

Wayland capture. Vulkan compositor. Local Whisper. An iPhone for a camera. MCP. Five parts that were never meant to share a body.

## Features

- **Capture & Screenshots**: Floating Wayland pill with a live PipeWire microphone VU meter that automatically hides out of screenshots and same-monitor recordings. Hardware capture via `gpu-screen-recorder` (NVENC / VA-API HEVC, AV1, or H.264, 1-second keyframes, up to 240 fps, discrete `system` and `mic` tracks, multi-monitor follow capture, and instant replay buffer). Includes Quick Annotate (`G` toggles framed studio backdrops) and an interactive Scroll Capture HUD.
- **Auto-Zoom, Motion & Reframing**: 60 Hz Hyprland IPC cursor and shape tracking normalized to logical monitor geometry so fractional scaling and rotated displays stay accurate. Click-triggered zooms, 4 SDF vector cursor shapes with velocity trail blur, 9-tap Catmull-Rom bicubic zoom/downscale, 16-tap IGN-jittered motion blur, subtle 3D zoom tilt, and pre-blurred wallpaper backdrops. Resolution-preserving fixed aspect ratios (`16:9`, `21:9`, `4:3`, `1:1`, `4:5`, `9:16`) with cursor-following vertical reframe.
- **Timeline & Webcam**: Draggable and resizable zoom blocks, speed ramps, captions, and webcam keyframes with magnetic snapping, double-click zoom placement, quiet-pause waveform highlights (click to cut), and hover frame preview. Keyboard controls include `J`/`K`/`L` shuttle, hold `Space` for 2× playback, `I`/`O` trim, `S` cut, `Z` zoom, `R` speed ramp, `C` caption, `[` / `]` marker navigation, and `Ctrl+Z` / `Ctrl+Y` undo/redo. Cut transitions (`cut`, `fade`, `dissolve`, `zoom-punch`) and a movable, resizable webcam face bubble (Circle, Squircle, Rounded) with Auto-Shrink on Zoom, layout keyframes (`bubble`, `fullscreen`, `split`, `hidden`), and iPhone-as-camera support.
- **Silence Removal, Local Captions & Agent Control**: Automatic silence removal using `silencedetect` with a 180 ms natural breath margin. Local speech-to-text captions via `voxtype` or `whisper-cli` with word-level timestamps, `.srt`/`.vtt` export, and burned-in word-highlighted styles (`pill`, `karaoke`, `bold`, `outline`, `minimal`). Full programmatic control through a bridge-backed MCP server (`reaper mcp`) and local HTTP API (`reaper agent`).

## Architecture

Reaper runs as a three-layer native pipeline built for Wayland and Hyprland:

1. **Floating Wayland Overlay (`reaper-overlay`)**: A `gtk4-layer-shell` surface rendered on CPU via Cairo so it avoids allocating an extra GL or Vulkan GPU context on NVIDIA. It floats across workspaces without stealing keyboard focus, drags across multi-monitor setups (right-click or long-press the handle for controls, including hiding the pill), and parks itself out of captures.
2. **Rust Capture & 10-bit GPU Compositor (`reaper-core`, `reaper-scene`, `reaper-render`, `reaper-bridge`)**: Reads cursor and shape telemetry directly from Hyprland's `.socket.sock` / `.socket2.sock` IPC, captures video with `gpu-screen-recorder`, and immediately generates a 1080p short-GOP H.264 preview proxy (vendor-aware NVENC, Intel `iHD`, AMD `radeonsi` VA-API, or CPU fallback) plus streaming waveform peaks when recording stops. Final exports run through an end-to-end 10-bit Vulkan/wgpu compositor to 10-bit HEVC or AV1 (with automatic 8-bit and software fallback), live progress with cancellation, and clipboard copy.
3. **Studio UI (`reaper-bridge` or Electron)**: Served directly by `reaper-bridge` or run as an Electron window, with dark and light themes and live preview parity for 3D tilt, follow-reframe, and cut transitions.

## Quick Start

Tested on Arch Linux, Omarchy, and Hyprland.

### 1. Install Dependencies & Build

```sh
# Runtime dependencies (Arch / Omarchy)
sudo pacman -S --needed gpu-screen-recorder grim slurp wl-clipboard ffmpeg tesseract pipewire gtk4 gtk4-layer-shell

# Build Rust binaries and Studio UI
cargo build --release --workspace
bun install && bun run build

# Optional: install into ~/.local
./bin/reaper install --prefix "$HOME/.local"
```

### 2. Run

```sh
./bin/reaper pill          # Toggle the floating Wayland capture pill
./bin/reaper studio        # Open the Studio UI
./bin/reaper shot annotate # Capture a region into Quick Annotate (G toggles backdrop)
./bin/reaper shot delay 3 window # This window in 3 s (monitor, window, all or region); Esc cancels
./bin/reaper scroll-shot   # Launch the interactive Scroll Capture HUD
./bin/reaper pause         # Pause an active recording
./bin/reaper resume        # Resume a paused recording
./bin/reaper doctor        # Check environment, encoders, PipeWire, STT, and bridge health
```

### 3. Hyprland Configuration

Add these rules and keybinds to your Hyprland config:

```ini
# Blur for floating overlays and default sizing for the Studio window
layerrule = blur on, blur_popups on, ignore_alpha 0.25, no_anim on, match:namespace ^reaper-(pill|toast|pin|pins-tray|annotate|scroll|glass)$
windowrule = float on, center on, size (monitor_w*0.84) (monitor_h*0.84), match:class ^io\.github\.kitsunekode\.Reaper$

# Hotkeys
bind = SUPER SHIFT, K, exec, reaper pill
bind = SUPER ALT, K, exec, reaper studio
```

### 4. Screenshots

| Command | What it does |
| --- | --- |
| `reaper shot annotate` | Pick a region, then mark it up. The shot is copied and saved before the editor opens, so Esc still leaves a screenshot. Enter copies the edit, Ctrl+S saves it over the shot, Ctrl+Shift+S saves it as a new one. |
| `reaper shot quick` | Pick a region: copied and saved, nothing else opens. |
| `reaper shot freeze` | Freeze the screen, then pick a region or click a window. |
| `reaper shot window` | The focused window, with its own rounded corners as transparency (none when fullscreen). |
| `reaper shot monitor` | The keyboard-focused monitor. |
| `reaper shot all` | Every monitor in one image, at the sharpest monitor's scale. |
| `reaper shot ocr` | Pick a region; its text is copied. The language is `ocr_lang` in `~/.local/state/reaper/prefs.json` (passed to `tesseract -l`, `eng` by default, `eng+deu` for two). |
| `reaper shot delay [1-10] [mode]` | The same after a countdown (3 s and the monitor by default). Esc cancels. |

Screenshots go to `$XDG_PICTURES_DIR/Screenshots` (from the environment or
`user-dirs.dirs`, else `~/Pictures/Screenshots`) as
`Screenshot_YYYYMMDD_HHMMSS.png`, with the session's umask. The Studio's copy
is a hard link to the same file, not a second copy. While the session is
locked (kuwai's lock flag or Hyprland's session lock) only `monitor` and `all`
run, and no thumbnail is shown. The same file has `annotate_keeps_raw`
(true: Annotate saves the raw shot first) and `kuwai_skips_thumbnail` (true:
when kuwai hosts Reaper, its clipboard island shows the shot instead of the
corner thumbnail).

## Guides

- [AI Agent CLI & HTTP API](docs/AGENT-API.md) — Analyze silences, patch edits, compose timelines, and trigger hardware-accelerated renders from agents or scripts.
- [Formats, Reframing & Export Mark](docs/FORMATS.md) — Presets for YouTube, Reels, TikTok, Shorts, X, and LinkedIn, cursor-following vertical reframe, safe areas, and the optional Shot on REAPER mark.
- [iPhone as Camera on Linux](docs/IPHONE-CAMERA.md) — Use an iPhone over USB (`iproxy`) or Wi-Fi (`v4l2loopback` / RTSP) as a webcam source.
- [Troubleshooting & Platform Notes](docs/TROUBLESHOOTING.md) — Wayland, Hyprland, NVIDIA, PipeWire, and FFmpeg edge cases and how Reaper handles them.

## License & Credits

Reaper is free software under the **GNU General Public License v3.0 or later** — see [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).

Design craft, ergonomics, and studio presentation take inspiration from [Screen Studio](https://www.screen.studio/), [Excalidraw](https://excalidraw.com/), [Rex](https://rex.sh/), [Sonner](https://sonner.emilkowal.ski/), [gyotaku](https://github.com/dmmulroy/gyotaku), [Omarchy](https://omarchy.org/), [pocket-dots](https://github.com/pocket-dots), and Panacea.
