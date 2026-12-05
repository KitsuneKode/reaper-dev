import { drawDemoStudioFrame } from "../../lib/artwork";
import { fetchProjectFilmstrip, fetchProjectPeaks, mediaUrl } from "../../lib/bridge";
import { DEMO_SILENCES } from "../../lib/presets";
import type { FilmstripGrid, VideoProject } from "../../lib/types";
import type { PreviewQuality } from "./previewSettings";

const MAX_DECODE_MS = 10 * 60 * 1000;

/** What the preview plays. Full quality plays the original recording and the camera file. */
export function videoSources(project: VideoProject, mixRev: number, quality: PreviewQuality) {
  const demo = Boolean(project.demo_mode);
  const full = quality === "full";
  const mixUrl = demo ? null : mediaUrl(project.preview_audio_path);
  const videoSrc = demo
    ? null
    : mediaUrl(full ? project.video_path : project.proxy_path || project.video_path);
  const packedSrc =
    demo || full || !project.webcam_path ? null : mediaUrl(project.preview_video?.path);
  return {
    videoSrc,
    playbackSrc: packedSrc ?? videoSrc,
    webcamFileSrc: packedSrc ? null : mediaUrl(project.webcam_path),
    mixAudioSrc: mixUrl ? `${mixUrl}${mixUrl.includes("?") ? "&" : "?"}rev=${mixRev}` : null,
  };
}

export type VideoSources = ReturnType<typeof videoSources>;

export function demoPeaks(durationMs: number, n = 480): number[] {
  const out: number[] = [];
  let seed = 7;
  const rnd = () => {
    seed = (seed * 16807) % 2147483647;
    return seed / 2147483647;
  };
  for (let i = 0; i < n; i++) {
    const t = (i / n) * durationMs;
    const quiet =
      t < 900 || DEMO_SILENCES.some(([a, b]) => t >= a + 80 && t < b - 80) || t > durationMs - 500;
    const syllable = 0.5 + 0.5 * Math.sin(t / 130 + Math.sin(t / 610) * 2);
    const phrase = 0.55 + 0.45 * Math.sin(t / 1400 + 1.2);
    out.push(
      quiet ? 0.03 + rnd() * 0.03 : Math.min(1, 0.12 + syllable * phrase * 0.75 + rnd() * 0.18),
    );
  }
  return out;
}

function audioContextCtor(): typeof AudioContext | undefined {
  return (
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
  );
}

function bucketPeaks(data: Float32Array, n: number): number[] {
  const step = Math.max(1, Math.floor(data.length / n));
  const peaks: number[] = [];
  let max = 0;
  for (let i = 0; i < n; i++) {
    let peak = 0;
    const start = i * step;
    const end = Math.min(data.length, start + step);
    for (let j = start; j < end; j += 8) peak = Math.max(peak, Math.abs(data[j] ?? 0));
    peaks.push(peak);
    max = Math.max(max, peak);
  }
  return max > 0 ? peaks.map((p) => Math.sqrt(p / max)) : peaks;
}

/** How long a waveform's audio or a filmstrip image may take to download. */
const MEDIA_LOAD_TIMEOUT_MS = 60_000;

async function decodePeaks(url: string, signal: AbortSignal, n = 600): Promise<number[] | null> {
  const AC = audioContextCtor();
  if (!AC) return null;
  const res = await window.fetch(url, {
    signal: AbortSignal.any([signal, AbortSignal.timeout(MEDIA_LOAD_TIMEOUT_MS)]),
  });
  if (!res.ok) return null;
  const buf = await res.arrayBuffer();
  const ctx = new AC();
  try {
    const audio = await ctx.decodeAudioData(buf);
    return bucketPeaks(audio.getChannelData(0), n);
  } finally {
    void ctx.close();
  }
}

export async function loadPeaks(
  projectId: string,
  videoSrc: string,
  durationMs: number,
  signal: AbortSignal,
): Promise<number[] | null> {
  const cached = await fetchProjectPeaks(projectId);
  if (signal.aborted) return null;
  if (cached && cached.length > 0) return cached;
  if (durationMs > MAX_DECODE_MS) return null;
  return decodePeaks(videoSrc, signal).catch(() => null);
}

/** Same grid as the bridge makes (crates/reaper-core/src/filmstrip.rs). */
const SPRITE_TILE_W = 160;
const SPRITE_COLS = 10;
const SPRITE_MAX_TILES = 300;
const SPRITE_MIN_INTERVAL_MS = 500;

/** A decoded sprite and the bytes CSS paints it from; the caller makes (and frees) the URL. */
export interface FilmSpriteSource {
  /** What the hover card draws a tile from. */
  image: CanvasImageSource;
  blob: Blob | null;
  dataUrl: string | null;
  cols: number;
  count: number;
  tileW: number;
  tileH: number;
  intervalMs: number;
}

export interface FilmSprite extends FilmSpriteSource {
  /** What CSS paints the tiles from. */
  url: string;
}

export function spriteGrid(
  width: number,
  height: number,
  durationMs: number,
): Omit<FilmstripGrid, "path"> {
  const interval = Math.max(SPRITE_MIN_INTERVAL_MS, Math.ceil(durationMs / SPRITE_MAX_TILES));
  const count = Math.max(1, Math.min(SPRITE_MAX_TILES, Math.ceil(durationMs / interval)));
  const raw = Math.max(2, Math.round((SPRITE_TILE_W * Math.max(1, height)) / Math.max(1, width)));
  const tileH = Math.min(320, Math.max(32, raw + (raw % 2)));
  const cols = Math.min(SPRITE_COLS, count);
  return {
    cols,
    rows: Math.ceil(count / cols),
    count,
    tile_w: SPRITE_TILE_W,
    tile_h: tileH,
    interval_ms: interval,
  };
}

/** The tile closest to `ms`. */
export function spriteTileAt(sprite: Pick<FilmSprite, "count" | "intervalMs">, ms: number): number {
  const i = Math.round(Math.max(0, ms) / Math.max(1, sprite.intervalMs));
  return Math.min(sprite.count - 1, i);
}

export function spriteTileRect(
  sprite: Pick<FilmSprite, "cols" | "tileW" | "tileH">,
  index: number,
): [number, number, number, number] {
  const col = index % sprite.cols;
  const row = Math.floor(index / sprite.cols);
  return [col * sprite.tileW, row * sprite.tileH, sprite.tileW, sprite.tileH];
}

/** Paints tile `index` to cover a `w`×`h` box, centred, as a CSS background. */
export function spriteTileStyle(
  sprite: Pick<FilmSprite, "url" | "cols" | "count" | "tileW" | "tileH">,
  index: number,
  w: number,
  h: number,
): { backgroundImage: string; backgroundSize: string; backgroundPosition: string } {
  const s = Math.max(w / sprite.tileW, h / sprite.tileH);
  const rows = Math.ceil(sprite.count / sprite.cols);
  const [x, y] = spriteTileRect(sprite, index);
  const dx = (w - sprite.tileW * s) / 2 - x * s;
  const dy = (h - sprite.tileH * s) / 2 - y * s;
  return {
    backgroundImage: `url(${sprite.url})`,
    backgroundSize: `${sprite.cols * sprite.tileW * s}px ${rows * sprite.tileH * s}px`,
    backgroundPosition: `${dx}px ${dy}px`,
  };
}

function demoSprite(width: number, height: number, durationMs: number): FilmSpriteSource | null {
  const grid = spriteGrid(width, height, durationMs);
  const canvas = document.createElement("canvas");
  canvas.width = grid.cols * grid.tile_w;
  canvas.height = grid.rows * grid.tile_h;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  const tile = document.createElement("canvas");
  tile.width = grid.tile_w;
  tile.height = grid.tile_h;
  const tctx = tile.getContext("2d");
  if (!tctx) return null;
  for (let i = 0; i < grid.count; i++) {
    drawDemoStudioFrame(tctx, grid.tile_w, grid.tile_h, i * grid.interval_ms);
    const [x, y] = spriteTileRect({ cols: grid.cols, tileW: grid.tile_w, tileH: grid.tile_h }, i);
    ctx.drawImage(tile, x, y);
  }
  let dataUrl: string;
  try {
    dataUrl = canvas.toDataURL("image/jpeg", 0.8);
  } catch {
    return null;
  }
  return {
    image: canvas,
    blob: null,
    dataUrl,
    cols: grid.cols,
    count: grid.count,
    tileW: grid.tile_w,
    tileH: grid.tile_h,
    intervalMs: grid.interval_ms,
  };
}

/**
 * The take's filmstrip sprite, made once by the bridge (one ffmpeg pass), downloaded once
 * and decoded once here; the strip, the clip thumbnail and the hover card all read it.
 */
export async function loadFilmstrip(
  project: Pick<VideoProject, "id" | "width" | "height" | "duration_ms" | "demo_mode">,
  signal: AbortSignal,
): Promise<FilmSpriteSource | null> {
  if (project.demo_mode) return demoSprite(project.width, project.height, project.duration_ms);
  const grid = await fetchProjectFilmstrip(project.id, signal);
  const remote = grid ? mediaUrl(grid.path) : null;
  if (!grid || !remote || signal.aborted) return null;
  const res = await window
    .fetch(remote, {
      signal: AbortSignal.any([signal, AbortSignal.timeout(MEDIA_LOAD_TIMEOUT_MS)]),
    })
    .catch(() => null);
  if (!res?.ok || signal.aborted) return null;
  const blob = await res.blob();
  const image = await createImageBitmap(blob).catch(() => null);
  if (!image || signal.aborted) return null;
  return {
    image,
    blob,
    dataUrl: null,
    cols: grid.cols,
    count: grid.count,
    tileW: grid.tile_w,
    tileH: grid.tile_h,
    intervalMs: grid.interval_ms,
  };
}
