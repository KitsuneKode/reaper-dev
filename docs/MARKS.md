# Screenshot marks: one look, two painters

Reaper draws screenshot marks in two places: the studio's screenshot editor
(Canvas 2D, `src/editor/annotations.ts` and `src/editor/shotRender.ts`) and
Quick Annotate (Cairo, `crates/reaper-overlay/src/quick_annotate.rs`). This
page is the contract between them.

**The studio is the spec, and Cairo follows it.** Every number lives once in
`src/editor/markSpec.ts` (`MARK_SPEC`). `tests/fixtures/mark-spec.json` is the
same table for Rust, and `tests/markSpec.test.ts` keeps the two equal.

## What is already true (studio)

- The preview and the saved PNG are one renderer. The preview paints with the
  export's drawing code at preview size, and `scripts/shot-parity.ts` (in
  `bin/reaper-gate`) proves it in headless Chrome.
- Lengths are in units of `u = max(width, height) / 1440` of the source
  picture. Stroke is `stroke_width × 1.5 × u`, with thin, regular and bold at
  `stroke_width` 3, 4 and 6.
- Redactions live in source space and are painted before the crop. Marks live
  in frame space, above every redaction.

## Where Quick Annotate differs today

Read from `quick_annotate.rs` at `land/reconcile` 9e0fc5c. These are the
changes the Cairo follow-up makes.

| | Studio (spec) | Quick Annotate now |
|---|---|---|
| unit | `max / 1440`, no clamp | `max / 1600`, clamped to 0.75–3 |
| stroke | `stroke_width × 1.5u`: 4.5u, 6u, 9u | S/M/L: 3u, 5u, 8u |
| shadow | dy 1.1u, α 0.32, arrow outline spread 1.4u | dy 1.2u, α 0.32, arrow outline 1.6u |
| arrow polygon | head 4.2w, wing 2w (≥ 0.9w, ≤ 0.45 len), sweep 0.14, tail 0.22w, neck 0.5w | same |
| rect radius | 8u | 6u |
| highlight | α 0.34, radius 4u | α 0.38, radius 2u |
| spotlight | dim `rgba(8,8,12,.56)`, radius 10u, ring | none |
| step radius | 17u | font × 0.62u (S 11.2u, M 16.1u, L 23.6u) |
| step shadows | (2.4, .10), (1.3, .16), (0.5, .22), dy 1.4u | (2.6, .10), (1.4, .16), (0.6, .22), dy 1.6u |
| step rim | 2.5u solid white ring | 1.2u white at α 0.35, inset 0.6u |
| step numeral | 700, 17u, Geist | Bold, r × 1.12 (× 0.86 above 99), tnum |
| ink on fill | luma > 0.6 → `#0A0A0A`, else white | luma > 0.62 → `#141416`, else white |
| text | always a pill; 600, 20u; height 38u, pad 12u, radius 9u | pill or outlined; S/M/L 18, 26, 38u; pad 0.42 × 0.2 px; radius 0.34 px |
| text shadows | (2.9, 2, .05), (1.6, 1.3, .08), (0.6, 0.6, .12) | (3.2, 2.2, .05), (1.8, 1.4, .08), (0.7, 0.7, .12) |
| text faces | Geist | Sans (600), Bold (Heavy), Mono (600), Serif (italic) |
| pixelate | image-aligned grid, cell max(12, 20u) | block max(14u, short side / 3, 8), per region |
| blur | coarse grid 24u upscaled to 10u, smoothed | half-block mosaic then 3 × box blur (radius = block) |
| solid | `#000000`, radius 6u | black, square corners |
| redaction while drawing | the real effect, from cached cells | a 35 % veil with a dashed outline |
| swatches | Amber, Red, Green, Iris, Black, White | Red, Yellow, Blue, Green, White |
| crop | zoom 1–2.5 plus pan, aspect kept | free rectangle |
| frame | stored `frame.padding` | 6 % of the short side, 32–96 px |

Quick Annotate's pixelate rule (`short / 3`) gives bigger blocks on big
regions than the studio's fixed grid. Both keep a block above one line of UI
text (≥ 14 px at 1600), so neither lets a glyph survive. The studio's grid is
image-aligned, so moving a redaction never reshuffles its blocks. The
follow-up takes the studio grid but keeps the `short / 3` floor as
`MARK_SPEC.redact.pixelateShortFraction` (a studio change too, so both stay
equal).

## The follow-up (Cairo), in order

Do this only after `feat/pill-monitors` has merged into `land/reconcile`.
Every step has a test before it lands.

1. **Read the spec, don't copy it.** Quick Annotate loads
   `tests/fixtures/mark-spec.json` with `include_str!` into a `MarkSpec`
   struct (serde). It drops its own literals: `unit_for` becomes
   `max / spec.unit_basis`, `Size` maps to `stroke_width` 3, 4 and 6, and
   `draw_step`, `draw_text`, `shadowed` and the rect and highlight radii read
   the table. A Rust test asserts that every key in the JSON is read (so a new
   studio key fails Rust until Cairo draws it).
2. **Geometry agreement.** A Rust test reads
   `tests/fixtures/mark-agreement.json`. That file is generated from the
   studio's own functions for four picture sizes (1440×900, 2560×1600,
   5120×1440, 800×600). For each case it asserts, to 0.01 px:
   - the unit
   - the three stroke widths
   - the shadow offset
   - both arrow polygons (a long one, and a short one that must keep its head)
   - the rect box and radius
   - the highlight radius
   - step radius and numeral size
   - text size, height and padding
   - the redaction radius
   - the three redaction cell grids

   `arrow_path` needs no change beyond `w`.
3. **Pixel agreement.** `scripts/mark-agreement.ts` renders each fixture mark
   two ways and compares them with the scaled-parity limits (mean ≤ 2.5, ≤ 2 %
   of pixels off by more than 24):
   - with the studio's `renderShotComposite` (padding 0, radius 0) in headless
     Chrome
   - with Cairo's `flatten` through a small `reaper-overlay` test binary that
     writes PNGs under `$TMPDIR`

   It goes in the gate next to `shot-parity`. Text is compared by box only
   (Pango and Chrome shape differently).
4. **Real blur while drawing.** On pointer-down with the Redact tool, build
   the studio's cells for the shown image once:
   - pixelate: the image scaled down to the cell grid, nearest-neighbour
   - blur: the coarse grid smoothed up to the fine one

   Each motion event paints only the draft rectangle from those cells, clipped
   to its rounded rect, into the overlay's existing draft pass. No
   `redacted_base` rebuild until release. The cells are at most 1/100 of the
   picture, so a 5K shot costs under 1 ms a frame. The dashed outline stays,
   above the effect, so the edge is still findable.
5. **Pointer to photon at display rate.** Motion events queue one
   `queue_draw` per frame (`add_tick_callback`) instead of drawing per event.
   The draft and the selection draw on top of a cached surface of the
   committed marks, rebuilt only when history changes; today every mark is
   redrawn per frame. Measure in the sandbox (below), not on the owner's
   desktop.
6. **Editable marks after Quick Annotate.** A saved screenshot has two images.
   `image_path` is the cropped project base with solid, pixelated and blurred
   redactions baked into its pixels. `picture_path` is the rendered image for
   sharing, including the visible marks and any Quick Annotate frame. Copy
   puts the rendered image on the clipboard, and Pin uses the rendered image.

   `ScreenshotProject.annotations` keeps arrows, rectangles, ellipses, pen
   strokes, highlights, text and steps editable over the project base.
   Coordinates are relative to the cropped pixel bounds. The three mark sizes
   map to `stroke_width` values of 3, 4 and 6. Text may include `font`
   (`sans`, `display` or `mono`, defaulting to `sans`) and `pill` (defaulting
   to true). Reopening an annotated project uses the baked base and these
   marks. Studio Part D consumes the same fields.

## Measuring Quick Annotate (sandbox only)

Use `~/Projects/rice/bin/kuwai-sandbox-session`: a headless Hyprland with two
monitors at scale 1.333 and 1.0. Never the owner's desktop. In the sandbox:

- **hotkey → frozen selector**: from the bind's `exec` to the first committed
  frame of the selector surface (`WAYLAND_DEBUG=1` timestamps of its first
  `wl_surface.commit` with a buffer).
- **selection → editor visible**: from the selection's button-up to the first
  editor frame with the image drawn.
- **pointer → photon while drawing**: synthetic pointer motion *inside the
  sandbox's own seat*, timestamping each motion event against the next frame
  callback. Report p50/p95 at 60 Hz and at 144 Hz.

Before numbers come from the same runs on `land/reconcile`, then after.

## Changing a mark's look

1. Change `src/editor/markSpec.ts`.
2. Run `REAPER_UPDATE_FIXTURES=1 bun test tests/markSpec.test.ts`, then
   `bunx oxfmt --write tests`.
3. Run `bun run scripts/shot-parity.ts`.
4. Once the follow-up has landed, the Rust agreement test fails until Cairo
   matches.
