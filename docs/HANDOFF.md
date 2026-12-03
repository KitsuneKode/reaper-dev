# Reaper handoff

Everything an agent needs to pick up Reaper work without losing context.
Written 2026-12-03. Read this, then `docs/DESIGN-BRIEF.md` and `docs/FORMATS.md`.

## 1. What Reaper is

A Linux/Hyprland screen recorder, screenshot tool and launch-video studio.

| Part | Where | What |
|---|---|---|
| Capture | `crates/reaper-core/src/capture.rs` | gpu-screen-recorder per track (screen, mic, system), V4L2 webcam via ffmpeg, Hyprland cursor/click/key telemetry, crash recovery, orphan reclaim |
| Projects | `crates/reaper-core/src/project.rs` | JSON projects with CAS revisions, `owned_media_path` / `confine_user_file` confinement |
| Export | `crates/reaper-core/src/export.rs` | dispatch to the GPU renderer, ffmpeg fallback |
| GPU render | `crates/reaper-render` | Vulkan (wgpu) compositor + NVENC, golden/parity tests |
| Motion | `crates/reaper-scene` | springs, EDL/time maps, zoom camera, follow-reframe crop track |
| Audio | `crates/reaper-audio` | RNNoise, EBU R128, multitrack mix, output-clock voice-over, music ducking |
| Bridge | `crates/reaper-bridge` | 127.0.0.1 HTTP API + SSE, token + one-time code, lanes (control, heavy, media, events, upload) |
| Overlay | `crates/reaper-overlay` | gtk4-layer-shell pill, freeze-frame screenshot, Quick Annotate, pins, toasts |
| MCP | `crates/reaper-mcp` | stdio MCP for agents |
| Studio | `src/` | React 19 + Vite + Tailwind 4, shadcn base-nova (Base UI) + Animate UI, Electron shell in `electron/` |
| Kuwai glue | `~/Projects/rice` | hypr/kuwai/binds.lua (Super+K family, reaper_keys.lua telemetry), rules.lua, systemd/reaper-bridge.service |

## 2. Branches and worktrees (all under `~/Projects/reaper/.worktrees/`)

| Worktree | Branch | State |
|---|---|---|
| `integrate` | `integrate/redesign` | Everything done so far (redesign, voice-over, formats, watermark, perf, tours, crash fix). Source of truth until it lands. |
| `landing` | `land/redesign-on-main` | Merging main `8ea5a3d` (transitions, captions, RangeBlock range editor, mic VU, scroll HUD) into `integrate`. When done, also merge `integrate/redesign` again to pick up `79b08f2` (mic-picker crash fix + error boundary) and this file. Then main fast-forwards to it. |
| `backend-p0`, `redesign`, `formats`, `narration` | merged | Done; keep for history. |
| `design-brief` | `docs/design-brief` | The brief; now also copied to `docs/DESIGN-BRIEF.md` here. |

| `reconcile` | `land/reconcile` | `land/redesign-on-main` + the Gemini audit batch (`wip/main-gemini-batch`, snapshotted from the main checkout's uncommitted files) + `feat/engine` (webcam clock map). Replaces `landing` as the branch main fast-forwards to. |

### Reconciliation of the Gemini batch (2026-12-03)

The batch and the redesign line built five features twice. One design was kept for each;
the other's real fixes were ported into it and the rest deleted.

| Feature | Kept | Ported from the other line | Removed |
|---|---|---|---|
| Vertical reframing | `frame.reframe: "follow"` (one `ReframeTrack` for preview, GPU and fallback, dead zone, spring, golden fixture) | nothing (the batch's crop had no dead zone or spring and no fallback) | `frame.fit`, `FRAME_FITS`, the Framing "Fill" control, `cover_fill` uniform, `screen_cover_factor` in the shader. Projects saved with `fit: "fill"` open as `reframe: "follow"` (`FrameStyleWire` in Rust, `migrateFrameFit` in `presets.ts`). |
| Aspect presets | `format.rs` / `format.ts` base canvases + `export_layout`, format presets (YouTube 1440p/4K via `canvas_height`) | 21:9 (2560×1080) and 4:3 (1440×1080) aspects; a fixed aspect with no format now exports at the recording's own resolution class (1440p take → 1440p canvas, up to 4K, capped by `max_height`): `export_out_height` / `exportOutHeight`, used by both exporters and the size label | the batch's `resolve_canvas_dims` scaling and its second `output_geometry` (the redesign had already moved both exporters to `format::export_layout`) |
| Captions | main's caption styles + the redesign's safe-area/mark placement in all three renderers | two-line wrap and the `bold` preset (preview, GPU), canvas-relative font size `30 × max(min(out)/1080, frame h/1080)` in preview, GPU **and** the libass fallback (fallback box height and `bold` outline too) | nothing |
| Webcam sync | `feat/engine`'s `CameraSync` clock map: `camera_rec.rs` ends an ffmpeg segment on pause and starts one on resume (never SIGSTOP), each segment's first frame from ffmpeg's wall-clock `start:`; `reaper_scene::{camera_time_ms, camera_runs, FramePlan}` used by the GPU export, the fallback and (`src/lib/cameraSync.ts`) the preview | the batch's VA-API webcam encode (non-NVIDIA render node + `LIBVA_DRIVER_NAME`, chosen once per take, libx264 if it fails within 80 ms); the batch's "keep `camera_sync` from the stored project when a client save omits it" (bridge) | `webcam_offset_ms` (spawn-time offset that ignored pauses) and its decoder/preview paths. It is still read: loading folds it into a one-segment `camera_sync` (`VideoProject::fold_legacy_camera_offset`, via `ReaperProjectWire`) and it is never written. |
| Peaks streaming | the batch's 64 KB streaming `generate_audio_peaks` | — | — (HANDOFF §5.4 builds on it) |

Kept from the batch without change in design: pill drag/multi-monitor, slurp in the overlay
thread, keyint/FPS clamps, eDP-1 double scaling, cursor_baked_in detection, click
attribution, monitor `first_frame_offset_ms` and `logical_width/height`, hybrid Intel+NVIDIA
VA-API, audio limiter/aresample/crossfade, auto-zoom cluster trimming, ai_cut fixes, 10-bit
decode, bridge hardening (CSP + Referrer-Policy on HTML next to the redesign's
Cache-Control, persisted secret, Host check, Range suffix, record/export exclusion, new
routes), MCP tools/resources/prompts (the vertical-short prompt now sets `reframe: "follow"`
and a format), 409 rebase / 401 reauth, redaction before crop, CommandMenu search, the
Electron VA-API switches (merged with the redesign's GPU rasterization switches). The
fallback refuses projects with monitor switches up front (it cannot render them); the
batch's refusal of every fixed aspect was dropped because the fallback renders formats.
Shader: the batch's "bicubic unless 1:1" sampling was kept, rewritten against the reframe
view rect.

Coordinator review fixes folded into the merge: Electron's VA-API decode switches
(`VaapiVideoDecodeLinuxGL`, `ignore-gpu-blocklist`) are opt-in with `REAPER_VAAPI_DECODE=1`
(hybrid laptops with `LIBVA_DRIVER_NAME=nvidia`); the Hyprland template's per-click
`bindn … reaper click` lines are commented out (opt-in: each click forks the CLI);
`reaper studio --dev` exports `REAPER_ALLOW_DEV_ORIGIN=1` before starting a bridge (a
running service needs it in its own environment); MCP decodes chunked bodies as bytes
(a chunk boundary inside a UTF-8 character panicked); `render-frame` writes the still to a
swept private temp file (`reaper-frame-*`) instead of the media folder and says
`composited: false` (it is the raw source; a composited still needs the shared render
plan, §5.3); demo scripts delete the `<id>-demo-*.kcap.json` they replace; deleting a
project also removes its voice-over takes, backdrop image and in-folder music unless
another project uses them (`video_media_paths`). The libass fallback lets two-line
captions grow away from their anchor (bottom captions grow up), so `lift_clear_of` still
holds with the one-line box it computes.

The main checkout `~/Projects/reaper` belongs to another agent (it may have uncommitted overlay files). Never edit it; never merge into it yourself unless your task says so.

## 3. Rules that came from real failures

- **The live desktop is the owner's.** Never launch the pill, overlay, Quick Annotate, a recording or the studio on it; never type, move the pointer or play media. Use headless Chrome (`playwright-core` in `node_modules`, `/usr/bin/google-chrome-stable`) against `bunx vite --port <free> --strictPort --host 127.0.0.1`. Any port except 1420 runs on sample data; `?data=worst|empty|one|huge` gives worst-case fixtures (dev only).
- **Real save paths** go through an isolated bridge: `env HOME=$E/home XDG_RUNTIME_DIR=$E/run REAPER_DATA_DIR=$E/data REAPER_BRIDGE_PORT=<free> REAPER_DIST_DIR=$PWD/dist ./target/debug/reaper-bridge`, mint a code with `POST /api/auth/code` (token in `$E/run/reaper/bridge.token`), open `/?code=…`. Never the real data dir or port 1421.
- **`/tmp` is near its per-user quota.** Put temp files, screenshots and `TMPDIR` under `~/.cache/<task>`.
- **The gate is the bar:** `TMPDIR=~/.cache/<task>/tmp bin/reaper-gate` (cargo fmt/clippy/tests, bun test, tsc, oxfmt, oxlint with @shadcn/lint, token ratchet, React Doctor must be 100/100, shellcheck).
- **Design tokens:** edit `tokens/design-tokens.json`, run `bun run tokens:gen`; never hardcode colours/sizes the tokens name; custom classes go in `src/styles/app.css` (or `@utility`) with contracts in `.oxlintrc.json`.
- **Base UI menus:** labels must sit inside `DropdownMenuGroup`/`RadioGroup` (a label outside crashed the app once). The studio has an error boundary; still test every menu you add by opening it headlessly.
- **Downloaded code is untrusted:** read it before using it; fetch through the T3 browser if a registry rate-limits curl.
- Commit only on your own branch; small focused commits.

## 4. Design language (already shipped)

Raised keys (`key key-solid|soft|line|accent|danger`), indigo accent for state only, Geist + Geist Mono with weights 400/500, inset panels instead of dividers, no borders inside borders, Animate UI motion on every primitive (exits faster than entrances, transform/opacity, reduced motion respected), shadcn sidebar, dev worst-case data, tours and a `?` shortcut sheet driven by `src/lib/keymap.ts` and `src/lib/tours.ts`. Full detail: `docs/DESIGN-BRIEF.md` (Kobra raise shadows, Volkan palettes, Ruben Hume gradients, Oliur greys, fonts).

## 5. Remaining work, in order

1. **Land on main** (in progress, `landing` worktree).
2. **Webcam sync.** Done on `reconcile` (2026-12-03). One clock map, `reaper_scene::CameraSync` (first-frame time per camera segment, pauses as discontinuities, versioned; legacy `webcam_offset_ms` folds into a one-segment map on load), drives capture (`camera_rec.rs`: a pause ends an ffmpeg segment, `-ts mono2abs` so ffmpeg's `start:` is the first frame's wall-clock time, resume waits for the previous segment to release the device, the input mode is negotiated from `-list_formats all` instead of a fixed MJPEG 720p, so v4l2loopback and raw-only cameras work), the GPU export (`camera_runs` → `CameraFeed`), the fallback (`PlannedRead` per run) and the studio. The studio plays a **packed preview** (`preview.rs`: the screen with the camera beside it, the camera laid on the screen clock by the same `camera_runs`, NVENC → VA-API → x264), built after the proxy and on demand (`POST /api/projects/{id}/preview` for older takes), and draws both regions from one `VideoFrame` per paint, so screen and camera can't drift apart. Proof: `preview::tests::packed_preview_…` decodes every frame of a packed file with time codes; `reaper-render` `camera_sync_markers_align_on_gpu_and_ffmpeg_exports` (flash + tone, 400 ms late start, two pauses, a cut, a 2× ramp): camera vs screen worst 0.0 ms on GPU and ffmpeg, tone worst 18.7 ms (inside one 30 fps frame). Studio, painted canvas frames, 60 fps screen + 30 fps camera, same edits, headless Chrome under load: two video elements p95 34 ms, max 100–3799 ms (seek jumps at the cut and ramp); packed p95 0 ms, max 33 ms (one tie at a frame boundary). Two ffmpeg traps found on the way: `overlay` in its default sync mode paired the camera one frame late after a segment that starts between frames (17 % of frames), fixed with `ts_sync_mode=nearest` in the preview and the fallback (needs ffmpeg ≥ 6.1); and two `drawImage` calls on one playing `<video>` can catch two different frames. Left: a monitor-switch take still draws its monitors from separate elements; live preview of a camera with no recorded file is unchanged.
2a. **Crash and power-loss proofing** (started on `reconcile` 2026-12-03, from the capture-engine review). Done: recovery is create-only (`project::create_project`): a take whose project was committed before the crash is never rewritten, only its journal is retired and the camera parts the project doesn't use are removed; the take journal (`<id>.active.json`) is written durably before the recorder spawns and rewritten after the spawn, at the end of start, and on every pause and resume, and lists the primary and every extra monitor track, the camera's parts with their logs and pauses, and each process as pid + start time + boot id (PID reuse, a reboot or another program never match); recovery holds a data-root lock (`media/.recovery.lock`), only signals a recorder whose identity matches and whose own bridge is gone, remuxes every track up to its last whole packet and checks that the tail decodes (trimming 1 s, then 3 s, if not), rebuilds the camera clock map from the journalled parts, and moves anything unreadable to `media/quarantine/` instead of deleting it; the camera join is validated (joined length within 100 ms + 40 ms per part of the parts) before it replaces anything, parts and logs are removed only after the project save, and a failed join keeps the parts in `camera_parts` (server-owned; the post-capture job joins them later); `delete_project` also removes the project's extracted frames; `reaper install` restarts an idle bridge (not while recording or exporting). Tests: `recovery_never_overwrites_a_committed_take` (recover twice, byte-identical project), `recovery_salvages_every_journalled_track_once`, `recovery_trims_a_truncated_take_and_quarantines_what_it_cannot_read` (hybrid fMP4 with its last 11 KB cut), `a_failed_camera_join_keeps_every_part_for_a_later_join`. Left, in order: (6) publish "recording" only after a first frame per source, cancellable permission waits; (7) supervise every child (exit reason, last progress; a failed secondary leaves a valid primary plus a recorded gap; don't accept a 1 KiB file at stop); (8) ENOSPC/EDQUOT handling, finalization headroom, time left across all tracks, don't kill a muxer still making progress, publish the telemetry path only after its write; telemetry checkpoints in bounded batches during the take; (9) anchor cursor/key events to the primary's monotonic first frame; (10) atomic record/export admission and throttle the previous proxy while recording; (11) meter the recorded mic, not the default source; (12) prepare-for-sleep inhibitor; (13) normalise fps once; (14) unique take directories, longer ids, monitor-name collisions. Then the capture stats feed and the soak harness (private compositor + PipeWire + v4l2loopback; frame-ID/flash/tone; 10 min and nightly 2 h gates), and end-to-end kill tests (SIGKILL of bridge and recorders, monitor and mic unplug, disk full, suspend).
3. **Fallback export parity.** Build one render plan (geometry, edit timing, overlays) used by both exporters. The fallback lacks: Follow-mode zoom tracking (centres instead), browser-bar chrome, cursor overlay, some captions/aspects. Route recoverable GPU failures to a backend that supports the plan, and report unsupported effects before rendering.
4. **Long takes.** One hour of stereo 48 kHz f32 is ~1.29 GiB per buffer; decode keeps the byte buffer while collecting floats; mixing holds several full-length buffers; peaks buffer a full decode and delay the proxy. Stream by blocks (keep DSP state across blocks: RNNoise, compressor, loudness), make every helper cancellable and reapable, generate peaks incrementally and schedule the proxy independently. Measure peak RSS before/after on a generated 30–60 min file.
5. **Small items:** drag handles for voice-over take `in_ms/out_ms` trim; a bridge delete route for discarded takes and cleanup of orphaned take files; a socket read timeout for stalled uploads (tiny_http has none); keyboard equivalents for range start edges; capabilities cached so studio start doesn't spawn ffmpeg.
6. **Quick Annotate** (only when the overlay files are free on main): staged, journalled saves so an interrupted redaction never leaves an unredacted copy; solid redaction by default (blur/pixelate as looks); keyboard and touch resize with larger handles and cycling overlapping marks; one-step text editing; Copy/Save/Pin/Open-in-Studio with distinct outcomes; restyle on generated GTK equivalents of the raised-key tokens.
7. **Brand:** logo, mark, app icon, named colours, brand book page (Codex).
8. **Landing page:** Next.js + shadcn + Motion site (Claude-2).

## 6. What to borrow from competitors

Patterns only; never copy code or assets.

**Screen Studio** (the closest competitor)
- Automatic zooms on clicks with spring motion, cursor smoothing, larger cursor, motion blur, cursor hidden when idle. *Have most; add motion blur on cursor and pan.*
- Auto speed-up of typing and idle stretches (detect from key telemetry and stillness, apply as speed ramps). *Missing; high value.*
- Camera layouts that switch per segment (bubble, side, full). *Have keyframes; make switching one click on the timeline.*
- Presets that remember the whole look (backdrop, padding, cursor, camera) and apply to new takes. *Add "Make this the default look".*
- Instant share: copy a file, a link, drag out. *Have copy file; add drag-out of the export.*

**CapCut**
- Auto captions with animated styles (word-by-word highlight, presets). *Have captions + styling; add word highlight presets.*
- A magnetic main track: removing a clip closes the gap; snapping to playhead, clips, markers. *Add snapping and ripple to the range editor.*
- Keyframes on any property with easing, editable on the timeline. *Generalise zoom keyframes.*
- Transition and text libraries previewed on hover. *Make transitions a small library with live hover preview.*
- Beat/marker sync for music cuts; voice enhance; silence cut. *Have silence cut and denoise; add markers from music beats.*
- Aspect switch with auto-reframe. *Shipped (Follow).*

**DaVinci Resolve** (architecture)
- A render queue: exports are jobs with progress, cancel, retry, history. *Have SSE progress; add a queue and history.*
- Proxy / optimized media and a smart render cache for heavy effects. *Have proxies; add a cache for rendered segments.*
- A real audio mixer (Fairlight-lite): per-track gain, mute/solo, meters, EQ/compressor, buses. *Have mute/solo for voice-over; extend to every track with meters.*
- Markers with notes, project snapshots and autosave versions. *Add snapshots on export and named versions.*
- Edit page discipline: J/K/L, I/O, blade, ripple/roll trims, keyboard-first. *Have J/K/L, I/O; add blade and ripple.*

**Architecture principles to keep**
- One render plan shared by preview, GPU export and fallback (no drift).
- One clock map (source ↔ output) used everywhere audio and video are placed.
- Asset table with typed tracks (screen, camera, mic, system, narration, music, captions) carrying stream index, first PTS, clock offset and discontinuities.
- Every long job is a cancellable, reapable job with progress over SSE.
- Every surface tested with worst-case data and opened headlessly in CI.
