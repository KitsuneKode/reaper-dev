# Screenshot marks: one look, two painters

Reaper draws screenshot marks in two places: the studio's screenshot editor
(Canvas 2D, `src/editor/annotations.ts` and `src/editor/shotRender.ts`) and
Quick Annotate (Cairo, `crates/reaper-overlay/src/quick_annotate.rs`). This
page is the contract between them.

**The studio is the spec, and Cairo follows it.** Every number lives once in
`src/editor/markSpec.ts` (`MARK_SPEC`). `tests/fixtures/mark-spec.json` is the
same table for Rust, and `tests/markSpec.test.ts` keeps the two equal.

## One mark model

- **Marks.** Both editors save and load the same `AnnotationItem`
  (`crates/reaper-core/src/project.rs`, `src/lib/types.ts`). Quick Annotate
  reads a saved project with `load_mark` and writes it with
  `editable_annotations`, so a mark made in either one opens in the other.
- **Tools, in toolbar and shortcut order.** Select V, Arrow A, Rectangle R,
  Ellipse O, Pen P, Highlight H, Spotlight L, Redact B, Text T, Step N.
  Quick Annotate adds Line D, Marker M, Image I and Crop C (see "Quick
  Annotate only" below). Redact styles are Pixelate (the default), Blur
  and Solid.
- **Freehand strokes are smoothed before they are kept.** Quick Annotate
  draws with a lazy brush (the ink trails the pointer by 2.5 screen px), then
  on release averages the interior points (weights 1 2 3 2 1, ends fixed) and
  keeps the fewest points within 0.5 screen px of that path, at most 400. The
  studio and Cairo draw the same stored points, so a stroke looks the same in
  both.
- **Swatches.** Amber, Red, Green, Iris, Black and White, from
  `MARK_SPEC.colors`. Quick Annotate's keys 1–6 pick them in that order.
- **Unit.** `u = max(max(width, height) / 1440, 0.75)` of the source picture.
  In Quick Annotate the source is the cropped picture.
- **Sizes.** Thin, regular and bold are `stroke_width` 3, 4 and 6. Any other
  width reads as thin (at most 3), bold (at least 6) or regular. Stroke is
  `stroke_width × 1.5u`. Text and step badges scale their whole box by 0.75,
  1 and 1.4.
- **Text.** The box is anchored at its left edge and centred vertically on
  the mark's point.
  - Height is `(38 + (lines − 1) × 25) × k`, where `k = size scale × u`.
    Padding is 12k across and 6.5k down; the radius is 9k.
  - Each face has its own weight and tracking:

    | Face | Font | Weight | Tracking |
    |---|---|---|---|
    | `sans` | Geist | 600 | −0.01 |
    | `display`, labelled Bold | Geist | 800 | −0.025 |
    | `mono` | Geist Mono | 600 | 0 |

  - `pill` (the default) puts white or near-black ink on a filled pill.
  - With `pill: false` the text is drawn in the mark's colour, inside a
    0.16 × font-size outline in `rgba(0, 0, 0, 0.55)`.
- **Steps.** Radius `17 × scale × u`. The numeral is `17 × scale × u` px,
  rounded; above 99 it is 0.78 of that.
- **Spotlight.** The picture outside a rounded box is dimmed (even-odd fill),
  with a thin ring around the box.
- **Redactions.** The cells are built from the whole picture, so moving a
  redaction never reshuffles its blocks.
  - Pixelate averages the picture into cells of `max(12, 20u)` px, drawn
    nearest-neighbour.
  - Blur scales a coarse grid of `max(12, 24u)` px up to a fine one of
    `max(6, 10u)` px, drawn smoothed.
  - Solid is `#000`.

  The rounded box (radius 6u) is grown by `r(√2 − 1) + 0.5` px. The corners
  then still cover every pixel of the box that was drawn, and no original
  pixel survives at a corner (`redactionShape`, `redaction_shape`). While a
  redaction is drawn, Quick Annotate paints the real effect from cached cells,
  with a dashed outline on top.

## Quick Annotate only

- **Line (D)** is saved as a `pen` with exactly two points, which the studio
  already draws as a straight stroke with the pen's width and shadow. Quick
  Annotate loads any two-point pen back as a line, with a handle at each end.
  Shift snaps it to 45°, like the arrow.
- **Marker (M)** is a wide translucent freehand stroke: width 12, 18 or 26
  units for the three sizes, the swatch colour at the highlight's alpha
  (`MARK_SPEC.highlight.alpha`), painted as one layer so crossings don't
  darken. **Image (I, or Ctrl+V)** places a picture, at most half the view and
  never scaled up, its pixels capped at the screenshot's longer side; corner
  handles keep its shape unless Shift is held.
- The studio has no `marker` or `image` kind yet. So a save **burns both into
  the base image** (`image_path`), above the redactions and below every
  editable mark, and leaves them out of `annotations`. They don't set
  `baked_redactions`. Inside one Quick Annotate session they stay movable,
  resizable and undoable; reopened later, they are part of the picture. The
  studio needs both kinds (and the fixture keys for their look) before they
  can stay editable.
- **Crop shapes:** Free, 1:1, 4:3, 3:2, 16:9 and 9:16 (Shift+C cycles). A
  fixed shape frames the largest box of that shape at once; a drag keeps the
  shape and stays inside the view.
- **Magnifier:** a loupe beside the pointer at 4× the view's zoom (pixel grid
  from 8 screen px per pixel) while drawing, cropping or resizing; Z keeps it
  on while hovering.
- **?** shows every key.

## How the two are kept equal

- `crates/reaper-overlay/src/mark_spec.rs` reads
  `tests/fixtures/mark-spec.json` with `include_str!`.
  - Every struct has `deny_unknown_fields`, so a new studio key fails Rust
    until Cairo reads it.
  - Quick Annotate has no look literals of its own. Unit, strokes, shadow,
    arrow, radii, spotlight, redaction, step, text, ink, fonts and swatches
    all come from the table.
- `cairo_agrees_with_the_studio_on_every_mark` (in `quick_annotate.rs`) reads
  `tests/fixtures/mark-agreement.json`.
  - The file is generated from the studio's own functions for 1440×900,
    2560×1600, 5120×1440 and 800×600.
  - Quick Annotate loads the studio's marks through `load_mark`. It must
    match, to 0.01 px:
    - the unit and the three strokes
    - the shadow offset
    - both arrow outlines (a long one, and a short one that keeps its head)
    - the rect box and its radius
    - the highlight, spotlight and redaction radii
    - the grown redaction box
    - for each size: step radius and numerals, text size, padding, line
      height, radius, and the one-line and two-line text boxes
    - the three redaction grids
- `the_swatches_are_the_studios` keeps the toolbar's colours equal to
  `MARK_SPEC.colors`.
- `scripts/shot-parity.ts` (in `bin/reaper-gate`) keeps the studio's preview
  and saved PNG one renderer. The `text-styles` fixture covers every face,
  pill and outlined text, multiline text, the three sizes, long step numbers
  and a spotlight.

Text is compared by box, not by glyph: Pango and Chrome shape type
differently.

## Quick Annotate saves, and what the studio can change

A saved screenshot has two images:

- `image_path` is the cropped project base. Pixelate, blur and solid
  redactions are burned into its pixels.
- `picture_path` is the rendered image for sharing: the base, the visible
  marks and any Quick Annotate frame. Copy and Pin use it.

`ScreenshotProject.annotations` keeps the other marks editable over the
base: arrows, rectangles, ellipses, pen strokes, highlights, spotlights,
text and steps. Coordinates are relative to the cropped pixel bounds.

When a save has burned in at least one redaction, it sets
`baked_redactions: true`. The studio opens the project in its screenshot
editor with every other mark editable. Its Marks section then says:
"Redactions made in Quick Annotate are part of this picture. They can't be
moved or removed." There is no undo for them, because they are not marks any
more. Redactions added later in the studio stay editable marks, as usual.

With `annotate_keeps_raw` (the default), the shot is saved to Pictures,
copied, and made a Studio project before Quick Annotate opens, so closing
the editor with Esc still leaves a screenshot. Enter copies the edit.
Ctrl+S renders the edit over the Pictures file: the Studio's base stays the
raw shot, because the two files were one hard link until then. Ctrl+Shift+S
leaves the raw shot alone and saves the edit as a new screenshot and project.

## Measuring Quick Annotate (sandbox only)

Use `~/Projects/rice/bin/kuwai-sandbox-session`: a headless Hyprland with two
monitors at scale 1.25 and 1.0 (`--monitors dual`). Never the owner's desktop. In the sandbox:

- **hotkey → frozen selector**: from the bind's `exec` to the first committed
  frame of the selector surface (`WAYLAND_DEBUG=1` timestamps of its first
  `wl_surface.commit` with a buffer).
- **selection → editor visible**: from the selection's button-up to the first
  editor frame with the image drawn.
- **pointer → photon while drawing**: synthetic pointer motion *inside the
  sandbox's own seat*, timestamping each motion event against the next frame
  callback. Report p50/p95 at 60 Hz and at 144 Hz.

Measured 2026-12-05 (release build, two headless monitors at 1.25 and 1.0,
Intel render node, `WAYLAND_DEBUG` against the `exec` time):

| Path | First committed frame |
| --- | --- |
| freeze picker, cold (no overlay running) | 132, 137, 152 ms |
| freeze picker, warm (overlay resident) | 83–94 ms (9 runs) |
| monitor shot, cold, to its thumbnail | 293 ms |
| window shot, warm, to its thumbnail | 317 ms |

About 40 ms of the warm path is the forwarding `reaper-overlay` process
loading GTK before it writes one line to `overlay.sock`; a client without
GTK would bring a warm picker to roughly 45 ms.


## Changing a mark's look

1. Change `src/editor/markSpec.ts`.
2. Run `REAPER_UPDATE_FIXTURES=1 bun test tests/markSpec.test.ts`, then
   `bunx oxfmt --write tests`.
3. Run `bun run scripts/shot-parity.ts`.
4. Run `cargo test -p reaper-overlay`: the spec and agreement tests fail
   until Cairo matches.
