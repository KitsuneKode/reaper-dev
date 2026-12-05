import type { AnnotationItem, ScreenshotProject } from "../lib/types";
import {
  cropOf,
  demoArtwork,
  drawAnnotation,
  drawRedaction,
  frameRadius,
  markFonts,
  needsRedactionCells,
  privacySignature,
  type RedactionCells,
  redactionCellSizes,
  type ShotGeometry,
  shotGeometry,
} from "./annotations";
import { paintBackdrop, whenBackdropReady } from "./composite";

type Ctx2D = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;
type Surface = HTMLCanvasElement | OffscreenCanvas;

/** A decoded screenshot, ready to draw without a decode on the main thread. */
export type ShotSource = ImageBitmap | HTMLImageElement | HTMLCanvasElement | OffscreenCanvas;

function scaleOf(ctx: Ctx2D): number {
  const m = ctx.getTransform();
  return Math.hypot(m.a, m.b) || 1;
}

function clipFrame(ctx: Ctx2D, g: ShotGeometry, radius: number) {
  ctx.beginPath();
  ctx.roundRect(g.pad, g.pad, g.W, g.H, radius);
  ctx.clip();
}

/** Backdrop, the frame's drop shadow and its fill, in output units. */
export function drawShotBase(ctx: Ctx2D, p: ScreenshotProject, g = shotGeometry(p)) {
  if (p.backdrop.kind !== "transparent") paintBackdrop(ctx, g.outW, g.outH, p.backdrop);
  const k = scaleOf(ctx);
  ctx.save();
  if (p.frame.shadow > 0) {
    ctx.shadowColor = `rgba(0,0,0,${0.16 + p.frame.shadow * 0.45})`;
    ctx.shadowBlur = p.frame.shadow * 64 * k;
    ctx.shadowOffsetY = p.frame.shadow * 22 * k;
  }
  ctx.beginPath();
  ctx.roundRect(g.pad, g.pad, g.W, g.H, frameRadius(p, g.W, g.H));
  ctx.fillStyle = "#FFFFFF";
  ctx.fill();
  ctx.restore();
}

/**
 * The image through the crop, with its redactions painted in source space first, so a crop
 * can never uncover a redacted pixel. Unclipped; the caller clips to the frame.
 */
export function drawShotContent(
  ctx: Ctx2D,
  p: ScreenshotProject,
  g: ShotGeometry,
  source: ShotSource | null,
  cells: RedactionCells | null,
  opts: { image?: boolean; redactions?: readonly AnnotationItem[] } = {},
) {
  const { W, H } = g;
  ctx.save();
  ctx.translate(g.pad, g.pad);
  const t = cropOf(p, W, H);
  if (t) {
    ctx.translate(t.tx, t.ty);
    ctx.scale(t.zoom, t.zoom);
    ctx.translate(-W / 2, -H / 2);
  }
  if (opts.image !== false) {
    const image = source ?? (!p.image_path ? demoArtwork(W, H) : null);
    if (image) {
      ctx.imageSmoothingEnabled = true;
      ctx.imageSmoothingQuality = "high";
      ctx.drawImage(image, 0, 0, W, H);
    }
  }
  for (const a of opts.redactions ?? p.annotations) {
    if (a.kind === "blur") drawRedaction(ctx, a, W, H, cells);
  }
  ctx.restore();
}

/** Every mark except redactions, in frame space, in the order they were made. */
export function drawShotMarks(
  ctx: Ctx2D,
  g: ShotGeometry,
  marks: readonly AnnotationItem[],
  hiddenId: string | null = null,
) {
  ctx.save();
  ctx.translate(g.pad, g.pad);
  for (const a of marks) {
    if (a.kind === "blur" || a.id === hiddenId) continue;
    drawAnnotation(ctx, a, g.W, g.H, null);
  }
  ctx.restore();
}

export interface ShotInput {
  project: ScreenshotProject;
  source: ShotSource | null;
  cells: RedactionCells | null;
}

/**
 * The saved picture: base, then the frame clip, then content and marks, on one surface.
 * `width` renders a smaller copy (thumbnails); `marks: false` leaves only redactions (OCR).
 */
export function renderShotComposite(
  canvas: Surface,
  { project, source, cells }: ShotInput,
  opts: { width?: number; marks?: boolean } = {},
) {
  const g = shotGeometry(project);
  const s = opts.width ? opts.width / g.outW : 1;
  canvas.width = Math.max(1, Math.round(g.outW * s));
  canvas.height = Math.max(1, Math.round(g.outH * s));
  const ctx = canvas.getContext("2d") as Ctx2D | null;
  if (!ctx) return;
  ctx.setTransform(s, 0, 0, s, 0, 0);
  drawShotBase(ctx, project, g);
  ctx.save();
  clipFrame(ctx, g, frameRadius(project, g.W, g.H));
  drawShotContent(ctx, project, g, source, cells);
  if (opts.marks !== false) drawShotMarks(ctx, g, project.annotations);
  ctx.restore();
}

function newSurface(w: number, h: number): Surface {
  if (typeof OffscreenCanvas === "function") return new OffscreenCanvas(w, h);
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  return c;
}

const sameDeps = (a: readonly unknown[], b: readonly unknown[]) =>
  a.length === b.length && a.every((v, i) => Object.is(v, b[i]));

/** One cached layer, drawn at scale `s` with the frame `pad` output units from its corner. */
class Layer {
  surface: Surface | null = null;
  scale = 1;
  pad = 0;
  private deps: readonly unknown[] = [];

  /** Same content, possibly at another size: it can stand in, stretched, while a slider moves. */
  holds(deps: readonly unknown[]) {
    return this.surface !== null && sameDeps(this.deps, deps);
  }

  ensure(
    w: number,
    h: number,
    s: number,
    pad: number,
    deps: readonly unknown[],
    draw: (ctx: Ctx2D) => void,
  ) {
    let surface = this.surface;
    const grown = !surface || surface.width !== w || surface.height !== h;
    if (!surface) {
      surface = newSurface(w, h);
      this.surface = surface;
    } else if (grown) {
      surface.width = w;
      surface.height = h;
    }
    if (!grown && s === this.scale && pad === this.pad && sameDeps(this.deps, deps)) return false;
    const ctx = surface.getContext("2d") as Ctx2D | null;
    if (!ctx) return false;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, w, h);
    ctx.setTransform(s, 0, 0, s, 0, 0);
    draw(ctx);
    this.deps = deps;
    this.scale = s;
    this.pad = pad;
    return true;
  }

  /** Draws the layer into the current geometry: 1:1 when it was built for it. */
  blit(ctx: Ctx2D, s: number, pad: number) {
    if (!this.surface) return;
    const k = s / this.scale;
    const d = s * (pad - this.pad);
    ctx.setTransform(k, 0, 0, k, d, d);
    ctx.drawImage(this.surface, 0, 0);
    ctx.setTransform(1, 0, 0, 1, 0, 0);
  }
}

export interface PreviewInput extends ShotInput {
  /** Width of the preview in device pixels; the height follows the picture's aspect. */
  width: number;
  /** The mark being drawn right now, not yet in the project. */
  draft: AnnotationItem | null;
  /** A mark hidden while its text is edited in place. */
  hiddenId: string | null;
  /** Bumped when something the painters read from outside the input (fonts, backdrop image) changes. */
  epoch: number;
  /**
   * False while the preview's scale is changing frame to frame (a padding drag): the image
   * layer is then stretched from its last build instead of resampled from the source, and the
   * caller paints once more, settled, when the drag rests.
   */
  settled?: boolean;
}

/**
 * The editor's preview. The same painters as `renderShotComposite`, at preview resolution,
 * cached in three layers so an edit repaints only what it touched: base (backdrop, shadow),
 * content (image and redactions) and marks. The visible canvas is the three, clipped to the
 * frame, in the same order the export draws them.
 */
export class ShotPainter {
  private base = new Layer();
  private content = new Layer();
  private marks = new Layer();

  paint(target: HTMLCanvasElement, input: PreviewInput): string[] {
    const { project, source, cells, draft, hiddenId, epoch } = input;
    const g = shotGeometry(project);
    const w = Math.max(1, Math.round(input.width));
    const s = w / g.outW;
    const h = Math.max(1, Math.round(g.outH * s));
    if (target.width !== w) target.width = w;
    if (target.height !== h) target.height = h;
    const radius = frameRadius(project, g.W, g.H);
    const f = project.frame;
    const rebuilt: string[] = [];
    if (
      this.base.ensure(w, h, s, g.pad, [project.backdrop, radius, f.shadow, g.W, g.H, epoch], (c) =>
        drawShotBase(c, project, g),
      )
    )
      rebuilt.push("base");
    const contentDeps = [source, cells, privacySignature(project), project.image_path, g.W, g.H];
    const stretch = input.settled === false && this.content.holds(contentDeps);
    if (
      !stretch &&
      this.content.ensure(w, h, s, g.pad, contentDeps, (c) =>
        drawShotContent(c, project, g, source, cells),
      )
    )
      rebuilt.push("content");
    const markDraft = draft && draft.kind !== "blur" ? draft : null;
    if (
      this.marks.ensure(
        w,
        h,
        s,
        g.pad,
        [project.annotations, markDraft, hiddenId, g.W, g.H, epoch],
        (c) =>
          drawShotMarks(
            c,
            g,
            markDraft ? [...project.annotations, markDraft] : project.annotations,
            hiddenId,
          ),
      )
    )
      rebuilt.push("marks");

    const ctx = target.getContext("2d");
    if (!ctx) return rebuilt;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, w, h);
    this.base.blit(ctx, s, g.pad);
    ctx.save();
    ctx.setTransform(s, 0, 0, s, 0, 0);
    clipFrame(ctx, g, radius);
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    this.content.blit(ctx, s, g.pad);
    if (draft?.kind === "blur") {
      ctx.setTransform(s, 0, 0, s, 0, 0);
      drawShotContent(ctx, project, g, source, cells, { image: false, redactions: [draft] });
      ctx.setTransform(1, 0, 0, 1, 0, 0);
    }
    this.marks.blit(ctx, s, g.pad);
    ctx.restore();
    if (stretch) rebuilt.push("stretched");
    return rebuilt;
  }
}

function resizedCanvas(src: CanvasImageSource, w: number, h: number, smooth: boolean): Surface {
  const out = newSurface(w, h);
  const ctx = out.getContext("2d") as Ctx2D | null;
  if (ctx) {
    ctx.imageSmoothingEnabled = smooth;
    if (smooth) ctx.imageSmoothingQuality = "high";
    ctx.drawImage(src, 0, 0, w, h);
  }
  return out;
}

async function resized(src: ShotSource, w: number, h: number): Promise<CanvasImageSource> {
  if (typeof createImageBitmap === "function") {
    try {
      return await createImageBitmap(src, {
        resizeWidth: w,
        resizeHeight: h,
        resizeQuality: "high",
      });
    } catch {
      // fall through to a canvas resize
    }
  }
  return resizedCanvas(src, w, h, true);
}

async function buildCells(src: ShotSource, W: number, H: number): Promise<RedactionCells> {
  const sizes = redactionCellSizes(W, H);
  const [pixelate, coarse] = await Promise.all([
    resized(src, ...sizes.pixelate),
    resized(src, ...sizes.blurCoarse),
  ]);
  const blur = resizedCanvas(coarse, ...sizes.blurFine, true);
  if (coarse instanceof ImageBitmap) coarse.close();
  return { pixelate, blur };
}

interface CellEntry {
  key: string;
  ready: RedactionCells | null;
  pending: Promise<RedactionCells>;
}

const cellCache = new WeakMap<object, CellEntry>();

/**
 * The redaction cells of a source, built once off the main thread and shared by the preview
 * at any zoom, the export, OCR and thumbnails. A few KB, whatever the screenshot's size.
 */
export function redactionCellsFor(src: ShotSource, W: number, H: number): Promise<RedactionCells> {
  const key = `${W}x${H}`;
  const hit = cellCache.get(src);
  if (hit?.key === key) return hit.pending;
  const entry: CellEntry = { key, ready: null, pending: Promise.resolve(null as never) };
  entry.pending = buildCells(src, W, H).then((cells) => {
    entry.ready = cells;
    return cells;
  });
  cellCache.set(src, entry);
  return entry.pending;
}

export function readyRedactionCells(src: ShotSource | null, W: number, H: number) {
  if (!src) return null;
  const hit = cellCache.get(src);
  return hit?.key === `${W}x${H}` ? hit.ready : null;
}

/** Resolves once the faces the marks are set in can draw, or after `timeoutMs`. */
export async function shotFontsReady(timeoutMs = 1500): Promise<boolean> {
  if (typeof document === "undefined" || !("fonts" in document)) return true;
  const load = Promise.all(markFonts(20).map((f) => document.fonts.load(f)))
    .then(() => true)
    .catch(() => false);
  const timeout = new Promise<boolean>((r) => window.setTimeout(() => r(false), timeoutMs));
  return Promise.race([load, timeout]);
}

/** Everything the saved picture needs before it is drawn: fonts, backdrop image, cells. */
export async function prepareShot(
  project: ScreenshotProject,
  source: ShotSource | null,
): Promise<ShotInput> {
  const { W, H } = shotGeometry(project);
  const image = source ?? (!project.image_path ? demoArtwork(W, H) : null);
  const [cells] = await Promise.all([
    image && needsRedactionCells(project.annotations) ? redactionCellsFor(image, W, H) : null,
    project.annotations.some((a) => a.kind === "text" || a.kind === "step")
      ? shotFontsReady()
      : true,
    whenBackdropReady(project.backdrop),
  ]);
  return { project, source, cells };
}

/** The saved picture as PNG bytes, encoded off the main thread where the browser can. */
export async function encodeShotPng(input: ShotInput): Promise<Blob> {
  const canvas = newSurface(1, 1);
  renderShotComposite(canvas, input);
  if ("convertToBlob" in canvas) return canvas.convertToBlob({ type: "image/png" });
  return new Promise((resolve, reject) =>
    canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("PNG encode failed"))), "image/png"),
  );
}

/** Decodes a screenshot off the main thread. Falls back to an <img> where fetch can't reach. */
/** How long a screenshot's pixels may take to arrive before the editor says it failed. */
export const SOURCE_LOAD_TIMEOUT_MS = 30_000;

function decodeWithin(img: HTMLImageElement, ms: number): Promise<void> {
  let timer = 0;
  const late = new Promise<never>((_, reject) => {
    timer = window.setTimeout(() => {
      img.src = "";
      reject(new Error("The screenshot took too long to load. Try again."));
    }, ms);
  });
  return Promise.race([img.decode(), late]).finally(() => window.clearTimeout(timer));
}

export async function loadShotSource(url: string, maxWidth?: number): Promise<ShotSource> {
  if (typeof createImageBitmap === "function") {
    try {
      const res = await fetch(url, { signal: AbortSignal.timeout(SOURCE_LOAD_TIMEOUT_MS) });
      if (res.ok) {
        const blob = await res.blob();
        if (!maxWidth) return await createImageBitmap(blob);
        const full = await createImageBitmap(blob);
        if (full.width <= maxWidth) return full;
        const small = await createImageBitmap(full, {
          resizeWidth: maxWidth,
          resizeHeight: Math.max(1, Math.round((full.height * maxWidth) / full.width)),
          resizeQuality: "high",
        });
        full.close();
        return small;
      }
    } catch {
      // fall back to an element below
    }
  }
  const img = new Image();
  img.crossOrigin = "anonymous";
  img.decoding = "async";
  img.src = url;
  await decodeWithin(img, SOURCE_LOAD_TIMEOUT_MS);
  return img;
}
