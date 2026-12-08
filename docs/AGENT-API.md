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

# Drop a chapter into the take recording now, at its current moment (hotkeys, Shuush, agents)
reaper note "Setup" --kind chapter --source shuush
reaper note "fix the copy here" --todo
reaper note "Intro" --kind chapter --project vid-abc1234567 --at 4000   # a saved take

# Everything one capture has, in one read: manifest, OCR text, notes, chapters, captions
reaper inspect ~/Pictures/Screenshots/shot.png --write   # --write keeps shot.png.reapercap
reaper inspect vid-abc1234567
```

### `.reapercap` manifests

`<media>.reapercap` is a small JSON file beside a capture:
`{"version": 1, "kind": "screenshot" | "recording", "media", "ocr_sidecar"?, "notes"?, "captions"?, "created_at", "dims"?: {"width", "height"}, "project_id"?, "duration_ms"?}`.
A relative path is read against the manifest's folder and may not leave it; sidecars are read only by their own suffix (`.ocr.json`, `.jsonl`, `.vtt` / `.srt`). Without a manifest, `reaper inspect` finds `<media>.ocr.json`, `<stem>.notes.jsonl` (or `notes.jsonl` beside a video) and `<stem>.vtt` / `.srt` by name.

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
| `GET`  | `/api/appearance`                | The desktop's light or dark mode (`{"mode": "dark" \| "light" \| null}`), for the studio's Auto theme         |
| `GET`  | `/api/audio/level`               | Current mic/system volume, mute state, and live PipeWire VU (`?live=1` or while recording)                      |
| `GET`  | `/api/events`                    | Server-Sent Events stream (`event: status`, `event: export`, `event: catalog`)                                  |
| `GET`  | `/api/wallpaper`                 | Imports the active Hyprland wallpaper (`awww`/`swww`) into media (deduplicated)                                 |
| `POST` | `/api/dialog/pick-image`         | Opens native image picker and imports into media                                                                |
| `POST` | `/api/screenshot/scroll-stitch`  | Stitches 2–32 confined PNG/JPEG/WebP scroll frames into a screenshot project                                    |
| `POST` | `/api/clipboard/copy-file`       | Copies a confined file as `text/uri-list` (`file://...`) to Wayland clipboard                                   |
| `GET`  | `/api/projects/:id/peaks`        | Returns 600-bucket normalized audio waveform peaks (generates on demand if missing)                             |
| `GET`  | `/api/projects/:id/filmstrip`    | Timeline filmstrip grid `{cols,rows,count,tile_w,tile_h,interval_ms,path}` for one JPEG sprite (tile k = frame at k × interval_ms); made on first ask in one ffmpeg pass, 503 while making. Raw recording pixels: a take's redactions are **not** applied |
| `POST` | `/api/projects/:id/transcribe`   | Runs local speech-to-text and saves word-timed captions via CAS; `{"draft": true}` returns them unsaved. Prefers the warm `voxtype transcribe --json --words` (decoder word times from `tdt` / `rnnt` / `whisper`; `estimated` times break cues on length only), falling back to `whisper-cli` / `whisper` |
| `POST` | `/api/notes`                     | Appends `{ kind: "chapter" \| "note" \| "todo" \| "marker", text, source?, project_id?, ts_ms? }` to the project's `<id>.notes.jsonl` (beside `<id>.reaper.json`); with no `project_id` it goes to the take recording now at its current moment (`409` when nothing records). Chapters become the take's chapter markers when it stops |
| `GET`  | `/api/notes`                     | Notes and the chapter markers they make, for the take recording now or `?project_id=<id>`: `{ project_id, recording, notes, chapters }` |
| `POST` | `/api/projects/:id/auto-zoom`    | Regenerates non-overlapping auto-zoom keyframes from recorded click telemetry                                   |
| `POST` | `/api/projects/:id/render-frame` | Extracts a frame PNG at `t_ms` for visual inspection. Raw recording pixels: a take's redactions are **not** applied (exports always apply them) |
| `POST` | `/api/projects/:id/demo-script`  | Writes scripted cursor/keystroke telemetry and regenerates auto-zooms                                           |
| `GET`  | `/api/projects/:id/captions.srt` | Downloads EDL-synced SubRip (`.srt`) captions honoring trims, cuts, and speed ramps                             |
| `GET`  | `/api/projects/:id/captions.vtt` | Downloads EDL-synced WebVTT (`.vtt`) captions                                                                   |
| `POST` | `/api/export/video`              | Runs synchronous GPU/hardware export (`{ project_id, options, expected_revision }`, `409` if busy or recording) |
| `POST` | `/api/export/video/start`        | Starts an asynchronous background export (`202 Accepted`, returns `{ job, active, project_id, revision, preset }`; takes `accept_fallback_gaps`)|
| `GET`  | `/api/export/status`             | Returns the active or last job: `job`, `project_id`, `revision`, `preset`, `progress`, `outcome` (`done`, `failed`, `cancelled`, `needs_consent` with `fallback_gaps`), `error`, `output_path`, `size_bytes`|
| `POST` | `/api/export/cancel`             | Cancels the active export; with `{ "job": n }` only if job `n` is still the one running (`{ cancelled, job }`)|

### Patchable Fields (`POST /api/projects/:id/patch`)

Supports `title`, `keep_pause_near_ms`, `transition` (`"cut"` | `"fade"` | `"dissolve"` | `"zoom-punch"`), `speed`, `speed_ramps`, `zooms`, `chapters`, `backdrop` (including `kind: "image"`, `image_path`, `image_blur`), `frame` (including `aspect` (`"auto" | "16:9" | "21:9" | "4:3" | "1:1" | "4:5" | "9:16"`), `reframe: "fit" | "follow"`, `tilt`), `format` (a preset id such as `"shorts"`, `"reels"`, `"youtube-1440"`), `webcam` (including `bg_blur` and `keyframes`), `cursor_style` (`"default"` | `"pointer"` | `"ibeam"` | `"dot"`), `captions`, `show_captions`, `caption_style` (`position`, `preset`: `"pill" | "karaoke" | "bold" | "outline" | "minimal"`, `font_scale`), and `audio_mix`.

## MCP Server (`reaper mcp`)

`reaper-mcp` speaks JSON-RPC 2.0 over stdio and delegates mutations and exports through `reaper-bridge` when running (with offline fallback to `reaper-core`).

- **Tools (17)**: `reaper_inspect_capture` (a `.reapercap`, picture, video or project id in one read), `reaper_add_note`, `reaper_list_notes`, `reaper_list_projects`, `reaper_get_project`, `reaper_patch_project`, `reaper_analyze_silences`, `reaper_transcribe`, `reaper_auto_zoom`, `reaper_render_contact_sheet`, `reaper_render_frame`, `reaper_scan_secrets`, `reaper_write_demo_script`, `reaper_export_video` (supports `async: true`), `reaper_export_status`, `reaper_export_cancel`, `reaper_record_status`.
- **Resources**: `reaper://projects`, `reaper://capabilities`, `reaper://projects/{id}/brief`, `reaper://projects/{id}/edl`.
- **Prompts**: `polish-product-demo`, `cut-for-vertical-short`.
- **Protocol**: negotiates MCP `2025-11-25` (also `2025-06-18`, `2025-03-26`, `2024-11-05`), returns `instructions` on `initialize`, and accepts JSON-RPC batches and notifications. Every tool carries a `title` and `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint: false`). A successful `tools/call` returns `structuredContent` (always an object: `reaper_list_projects` gives `{ count, projects }`) plus the same JSON as text; a runtime failure is `isError: true`.
- **Errors**: malformed requests `-32600`, unknown methods `-32601`, a missing or unknown tool or prompt name or non-object `arguments` `-32602`, an unknown resource URI or missing project `-32002`.
