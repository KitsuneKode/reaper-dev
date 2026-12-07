# Reaper Studio — Design Rules

Before building or changing UI in Reaper Studio, read this file alongside [tokens.css](src/styles/tokens.css).

## Surfaces

- **Never use native HTML `title=` attributes or raw pixel font sizes (`10px`) in Studio components; always wrap truncated or icon-only controls in `<Hint>` and use `--text-*` tokens.**
  Why: keeps tooltips visually consistent across dark/light themes and satisfies the automated token ratchet in `tests/tokens.test.ts`.
  <!-- 2026-12-07: verified against tests/tokens.test.ts native-title ratchet -->

## Interaction

- **Keep export destinations, codec choice, watermark toggle, and post-export copy/reveal inside one unified header surface (`ExportControls.tsx`) rather than splitting a native `<select>` and separate dropdown.**
  Why: eliminates hunting between the top bar and right sidebar before sharing a clip while combining destination speed, codec precision, and keyboard shortcuts without conflicts.
  <!-- 2026-12-07: "comprising of all the best of pros of everything with least conflicts" / "Eliminate split export mental model" -->

- **Never blindly overwrite the clipboard on OCR; present recognized text in an interactive select-to-copy sheet (`OcrTextPanel.tsx`) with `Copy selection` and `Copy all`.**
  Why: letting the user inspect and select the exact URL, code line, or snippet avoids clobbering their clipboard with raw full-page OCR output.
  <!-- 2026-12-07: "for ocr dont directly copy let us copy by ourselves or select it that way things would be more understandable and right" -->

## Motion

- **Animate only compositor-friendly `transform` and `opacity` (plus `background-color`/`color` on controls); never animate `box-shadow` or layout properties, gate hover motion under `@media (hover: hover) and (pointer: fine)`, honor `prefers-reduced-motion`, and keep keyboard shortcuts instant.**
  Why: keeps high-frequency studio controls crisp and jitter-free under active video playback.
  <!-- 2026-12-07: /animate + /review-animations pass on ExportControls and OcrTextPanel -->

## Audio & Media

- **Never attach extra `WebAudio` `createMediaElementSource` graphs to `<video>` playback just to drive UI level meters; compute inspector meters from precomputed `peaks` at the live playhead (rAF only while playing).**
  Why: avoids audio crackling and glitches during studio preview playback and keeps idle CPU at zero.
  <!-- 2026-12-07: "while playing there were some noises on the audio on the actual studio" -->
