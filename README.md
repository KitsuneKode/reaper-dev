# Reaper — Native Linux & Hyprland Launch-Video Studio

> **Screen Studio + Non-Destructive Screenshot Annotator + AI Auto-Cut + Hardware-Accelerated Video Engine**, built natively for **Hyprland**, **Arch**, and **Omarchy**.

## Why Reaper Exists

Linux creators and engineers have had to glue together five disconnected tools (`grim`, `slurp`, `satty`, `gpu-screen-recorder`, `kdenlive`/`ffmpeg`) and still didn't get smooth cursor interpolation, automatic click-triggered zooms, concentric launch-video framing, AI silence removal, or a floating capture pill that hides itself during recordings.

Reaper combines screenshot capture, multi-monitor screen recording, and launch-video post-production in a **3-layer architecture** built for Wayland/Hyprland:

1. **Native `gtk4-layer-shell` Floating Pill (`reaper-overlay`)**: lightweight Cairo CPU overlay (`GSK_RENDERER=cairo` + `GDK_DISABLE=gl:vulkan`, zero GL/Vulkan GPU context), floats across workspaces (`Layer.OVERLAY`, `KeyboardMode.NONE`), drags smoothly across multi-monitor setups (long-press or right-click the grip ear for progressive-disclosure controls including **Hide pill**), shows a **live PipeWire mic VU meter** while recording, includes **Quick Annotate** (`G` toggles framed studio backdrops) and an interactive **Scroll Capture HUD** (`reaper scroll-shot`), and automatically hides/parks itself out of screenshots and same-monitor recordings.
2. **Rust Capture & End-to-End 10-bit GPU Compositor (`reaper-core` + `reaper-scene` + `reaper-render` + `reaper-bridge`)**:
   - Direct Hyprland `.socket.sock` / `.socket2.sock` IPC cursor & shape tracking at 60 Hz normalized to **logical** monitor geometry (fractional scaling & rotation safe).
   - Hardware `gpu-screen-recorder` capture (NVENC / VA-API HEVC, AV1, or H.264, 1-second keyframes, up to 240 fps, discrete `system` / `mic` audio tracks, multi-monitor follow capture, and instant replay buffer).
   - Automatic background 1080p short-GOP H.264 preview proxy (vendor-aware NVENC / Intel `iHD` / AMD `radeonsi` VA-API with CPU fallback) + streaming waveform peak generation on stop.
   - Vulkan/wgpu 10-bit compositor (`rgba64be` → `Rgb10a2Unorm` → `rgba64le` → 10-bit `p010le` HEVC/AV1, with automatic 8-bit/software fallback) featuring 9-tap Catmull-Rom bicubic zoom/downscale, 16-tap IGN-jittered motion blur, 4 SDF vector cursor shapes + velocity trail blur, resolution-preserving fixed aspects (`16:9`, `21:9`, `4:3`, `1:1`, `4:5`, `9:16`) with `fit` and smart cursor-following `fill` (vertical auto-reframe), pre-blurred wallpaper backdrops, subtle 3D zoom tilt, per-segment speed ramps, dynamic webcam layout keyframes (`bubble` / `fullscreen` / `split` / `hidden`), cut transitions (`cut` / `fade` / `dissolve` / `zoom-punch`), multi-line burned-in word-highlighted Geist captions (`pill` / `karaoke` / `bold` / `outline` / `minimal`), live SSE export progress + cancel, and systemd-scoped clipboard copy.
3. **Minimal Craft Studio UI (`dist/` served directly by `reaper-bridge` or Electron)**:
   - Concentric geometry, Dark/Light studio modes, live 3D tilt, `fit`/`fill` framing & transition preview parity.
   - Pro timeline ergonomics: **draggable & resizable zoom blocks, speed ramps, captions, and webcam keyframes with magnetic snapping**, double-click zoom track to add, quiet-pause waveform highlights (click to cut), hover frame preview, `J/K/L` shuttle, hold `Space` for 2×, `I`/`O` trim, `S` cut, `Z` zoom, `R` speed ramp, `C` caption, `[` / `]` jump between markers, and `Ctrl+Z` / `Ctrl+Y` undo/redo.
   - Movable/resizable **Webcam Face Bubble** (Circle / Squircle / Rounded) with **Auto-Shrink on Zoom**, dynamic layout keyframes, and **iPhone-as-Camera** support.
   - **AI Remove Silences** (`silencedetect` with 180ms natural breath margin), **Local AI Auto-Captions** (`voxtype` / `whisper-cli` with word timestamps + `.srt`/`.vtt` export), and **Bridge-Backed MCP Server + Agent HTTP API** (`reaper mcp` / `reaper agent`).

## Quick Start (Arch / Omarchy / Hyprland)

```sh
# 1. Core runtime tools (Arch / Omarchy)
sudo pacman -S --needed gpu-screen-recorder grim slurp wl-copy ffmpeg gtk4 gtk4-layer-shell

# 2. Build Reaper binaries & Studio UI
cargo build --release --workspace
bun install && bun run build

# 3. Install into ~/.local (optional)
./bin/reaper install --prefix "$HOME/.local"

# 4. Launch
./bin/reaper pill          # Toggle the native Wayland floating capture pill
./bin/reaper pause         # Pause or resume an active recording
./bin/reaper studio        # Open Studio (served directly by reaper-bridge, zero dev server)
./bin/reaper shot annotate # Capture region straight into Quick Annotate (G toggles backdrop)
./bin/reaper scroll-shot   # Interactive scroll capture HUD (--cli for terminal loop)
./bin/reaper doctor        # Verify environment, encoders, PipeWire, STT, and bridge health
```

### Hyprland Integration (kuwai / Omarchy)

Add these rules and binds (already pre-wired in `kuwai`):

```ini
# Liquid Glass blur for the floating overlay (reaper-overlay hides/parks itself during capture)
layerrule = blur on, blur_popups on, ignore_alpha 0.25, no_anim on, match:namespace ^reaper-(pill|toast|pin|pins-tray|annotate|scroll|glass)$
windowrule = float on, center on, size (monitor_w*0.84) (monitor_h*0.84), match:class ^(io\.github\.kitsunekode\.Reaper|dev\.kuwai\.reaper)$

# Hotkeys
bind = SUPER SHIFT, K, exec, reaper pill
bind = SUPER ALT, K, exec, reaper studio
```

## Guides

- [AI Agent CLI & HTTP API](docs/AGENT-API.md) — Let AI agents analyze silences, patch edits, compose, and render NVENC launch videos.
- [iPhone as Camera on Linux](docs/IPHONE-CAMERA.md) — Use your iPhone over USB (`iproxy`) or Wi-Fi (`v4l2loopback` / RTSP) as your Webcam Face Bubble.
- [Real-World Linux Video Editor Edge Cases & Troubleshooting](docs/TROUBLESHOOTING.md) — Every Wayland, Hyprland, NVIDIA, PipeWire, and FFmpeg pitfall solved in Reaper.
