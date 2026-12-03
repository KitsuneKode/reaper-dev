# Reaper AI Agent CLI & HTTP API

Reaper is **agent-native**: every editing action (silence analysis, keeping specific pauses, adding auto-zoom keyframes, changing transitions/backdrops/speed/webcam PiP, and rendering via NVENC) is exposed over both `bin/reaper agent` and the token-authenticated local HTTP API (`http://127.0.0.1:1421`).

## Authentication

`reaper-bridge` generates a random 48-hex-char bearer token on startup and writes it with `0600` permissions to:

- `$XDG_RUNTIME_DIR/reaper/bridge.token` (fallback `~/.local/share/reaper/bridge.token`)

Pass it via `X-Reaper-Token: <token>` and `Content-Type: application/json` on all `POST` calls.

## CLI Workflow for AI Agents

```sh
# List all persisted projects (full JSON)
reaper agent projects

# List detected V4L2 / iPhone virtual cameras
reaper agent cameras

# 1. Analyze audio track for dead air / awkward silences (natural 180ms breath margin)
reaper agent analyze vid-abc1234567 --apply

# 2. Refine edits (e.g. "keep the pause around 8.5s, use dissolve transition, 1.15x speed")
reaper agent patch vid-abc1234567 '{"keep_pause_near_ms": 8500, "transition": "dissolve", "speed": 1.15}'

# 3. Hardware NVENC render (share | sharp | showcase | gif)
reaper agent render vid-abc1234567 sharp 60
```

## One-Shot Declarative Video Composition (`compose`)

Any AI agent can create, auto-cut, frame, zoom, and render a launch video from raw footage in a single JSON spec:

```json
{
  "title": "Reaper v0.0.3 Launch Take",
  "video_path": "/home/user/Videos/raw-take.mp4",
  "width": 1920,
  "height": 1080,
  "fps": 60,
  "duration_ms": 18000,
  "auto_cut": true,
  "transition": "fade",
  "speed": 1.15,
  "zooms": [
    {
      "id": "z-hero",
      "start_ms": 2000,
      "end_ms": 5800,
      "target_x": 0.42,
      "target_y": 0.36,
      "scale": 1.75,
      "easing": "smooth",
      "auto": false
    }
  ],
  "chapters": [
    { "t_ms": 0, "title": "Intro" },
    { "t_ms": 2000, "title": "Auto-Zoom Engine" }
  ],
  "export_preset": "sharp",
  "output_name": "reaper-launch-take"
}
```

Run:

```sh
reaper agent compose launch-spec.json
```

Returns `{ "project": { ... }, "export": { "output_path": "...", "size_bytes": ... } }`.

## HTTP & SSE Endpoints (`http://127.0.0.1:1421`)

All endpoints require `X-Reaper-Token: <token>` (or `?token=<token>` for `/api/events` and `/api/media`).

| Method | Path                             | Purpose                                                                                                         |
| ------ | -------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `GET`  | `/api/status`                    | Active recording state, elapsed ms, pause state, project id                                                     |
| `GET`  | `/api/audio/level`               | Current mic/system volume, mute state, and live PipeWire VU (`?live=1` or while recording)                      |
| `GET`  | `/api/events`                    | Server-Sent Events stream (`event: status`, `event: export`, `event: catalog`)                                  |
| `GET`  | `/api/wallpaper`                 | Imports the active Hyprland wallpaper (`awww`/`swww`) into media (deduplicated)                                 |
| `POST` | `/api/dialog/pick-image`         | Opens native image picker and imports into media                                                                |
| `POST` | `/api/screenshot/scroll-stitch`  | Stitches 2–32 confined PNG/JPEG/WebP scroll frames into a screenshot project                                    |
| `POST` | `/api/clipboard/copy-file`       | Copies a confined file as `text/uri-list` (`file://...`) to Wayland clipboard                                   |
| `GET`  | `/api/projects/:id/peaks`        | Returns 600-bucket normalized audio waveform peaks (generates on demand if missing)                             |
| `POST` | `/api/projects/:id/transcribe`   | Runs local speech-to-text (`voxtype` / `whisper-cli`) and saves word-timed captions via CAS                     |
| `POST` | `/api/projects/:id/auto-zoom`    | Regenerates non-overlapping auto-zoom keyframes from recorded click telemetry                                   |
| `POST` | `/api/projects/:id/render-frame` | Extracts a frame PNG at `t_ms` for visual inspection                                                            |
| `POST` | `/api/projects/:id/demo-script`  | Writes scripted cursor/keystroke telemetry and regenerates auto-zooms                                           |
| `GET`  | `/api/projects/:id/captions.srt` | Downloads EDL-synced SubRip (`.srt`) captions honoring trims, cuts, and speed ramps                             |
| `GET`  | `/api/projects/:id/captions.vtt` | Downloads EDL-synced WebVTT (`.vtt`) captions                                                                   |
| `POST` | `/api/export/video`              | Runs synchronous GPU/hardware export (`{ project_id, options, expected_revision }`, `409` if busy or recording) |
| `POST` | `/api/export/video/start`        | Starts an asynchronous background export (`202 Accepted`, returns `{ job, active, project_id }`)                |
| `GET`  | `/api/export/status`             | Returns active/last export job progress, outcome, error, and `output_path`                                      |
| `POST` | `/api/export/cancel`             | Cancels the active export job (`{ cancelled, job }`)                                                            |

### Patchable Fields (`POST /api/projects/:id/patch`)

Supports `title`, `keep_pause_near_ms`, `transition` (`"cut"` | `"fade"` | `"dissolve"` | `"zoom-punch"`), `speed`, `speed_ramps`, `zooms`, `chapters`, `backdrop` (including `kind: "image"`, `image_path`, `image_blur`), `frame` (including `aspect`, `fit: "fit" | "fill"`, `tilt`), `webcam` (including `bg_blur` and `keyframes`), `cursor_style` (`"default"` | `"pointer"` | `"ibeam"` | `"dot"`), `captions`, `show_captions`, `caption_style` (`position`, `preset`: `"pill" | "karaoke" | "bold" | "outline" | "minimal"`, `font_scale`), and `audio_mix`.

## MCP Server (`reaper mcp`)

`reaper-mcp` speaks JSON-RPC 2.0 over stdio and delegates mutations and exports through `reaper-bridge` when running (with offline fallback to `reaper-core`).

- **Tools (14)**: `reaper_list_projects`, `reaper_get_project`, `reaper_patch_project`, `reaper_analyze_silences`, `reaper_transcribe`, `reaper_auto_zoom`, `reaper_render_contact_sheet`, `reaper_render_frame`, `reaper_scan_secrets`, `reaper_write_demo_script`, `reaper_export_video` (supports `async: true`), `reaper_export_status`, `reaper_export_cancel`, `reaper_record_status`.
- **Resources**: `reaper://projects`, `reaper://capabilities`, `reaper://projects/{id}/brief`, `reaper://projects/{id}/edl`.
- **Prompts**: `polish-product-demo`, `cut-for-vertical-short`.
