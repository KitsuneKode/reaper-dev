import { FileX } from "lucide-react";
import { memo, useEffect, useRef, useState } from "react";
import { drawVideoComposite, onBackdropImageReady, outputGeometry } from "../editor/composite";
import { loadShotSource, prepareShot, renderShotComposite } from "../editor/shotRender";
import { mediaUrl } from "../lib/bridge";
import { backdropCss } from "../lib/presets";
import type { ReaperProject, ScreenshotProject } from "../lib/types";

const THUMB_W = 560;
const NEAR_VIEWPORT = "400px";

function useNearViewport<T extends Element>() {
  const ref = useRef<T>(null);
  const [near, setNear] = useState(() => typeof IntersectionObserver === "undefined");
  useEffect(() => {
    const el = ref.current;
    if (!el || near) return;
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) setNear(true);
      },
      { rootMargin: NEAR_VIEWPORT },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [near]);
  return { ref, near };
}
const POSTER_MS = 6400;

function CanvasThumb({
  project,
  scrub,
  onMissing,
}: {
  project: ReaperProject;
  scrub: number | null;
  onMissing: () => void;
}) {
  const ref = useRef<HTMLCanvasElement>(null);
  const at = project.kind === "video" && scrub !== null ? scrub * project.duration_ms : POSTER_MS;
  useEffect(() => {
    const c = ref.current;
    if (!c || project.kind !== "video") return;
    const draw = () => {
      const geo = outputGeometry(project);
      c.width = THUMB_W;
      c.height = Math.round((THUMB_W * geo.outH) / geo.outW);
      drawVideoComposite(c, project, at);
    };
    draw();
    if ("fonts" in document) void document.fonts.ready.then(draw);
    return project.backdrop.kind === "image" ? onBackdropImageReady(draw) : undefined;
  }, [project, at]);
  if (project.kind === "screenshot")
    return <ShotCompositeThumb project={project} onMissing={onMissing} />;
  return <canvas ref={ref} className="block h-full w-full object-cover" />;
}

/**
 * A screenshot with marks, a crop or redactions, drawn as it exports. Nothing but the backdrop
 * shows until the composite is ready, so a redacted pixel never reaches the library.
 */
function ShotCompositeThumb({
  project,
  onMissing,
}: {
  project: ScreenshotProject;
  onMissing: () => void;
}) {
  const ref = useRef<HTMLCanvasElement>(null);
  const [ready, setReady] = useState(false);
  const src = mediaUrl(project.image_path);
  useEffect(() => {
    const c = ref.current;
    if (!c) return;
    let alive = true;
    let owned: ImageBitmap | null = null;
    const draw = async () => {
      const source = src ? await loadShotSource(src, THUMB_W * 2) : null;
      if (source instanceof ImageBitmap) owned = source;
      const input = await prepareShot(project, source);
      if (!alive) return;
      renderShotComposite(c, input, { width: THUMB_W });
      setReady(true);
    };
    draw().catch(() => {
      if (alive) onMissing();
    });
    const off = project.backdrop.kind === "image" ? onBackdropImageReady(() => void draw()) : undefined;
    return () => {
      alive = false;
      off?.();
      owned?.close();
    };
  }, [project, src, onMissing]);
  return (
    <canvas
      ref={ref}
      className="block h-full w-full object-cover"
      style={{ visibility: ready ? "visible" : "hidden" }}
    />
  );
}

function needsComposite(project: ScreenshotProject): boolean {
  return project.annotations.length > 0 || (project.crop?.zoom ?? 1) > 1.001;
}

export const ProjectThumb = memo(function ProjectThumb({
  project,
  scrub = null,
}: {
  project: ReaperProject;
  scrub?: number | null;
}) {
  const videoRef = useRef<HTMLVideoElement>(null);
  const sample = project.kind === "video" ? project.demo_mode : !project.image_path;
  const durationMs = project.kind === "video" ? project.duration_ms : 0;
  const [missing, setMissing] = useState<string | null>(null);
  const view = useNearViewport<HTMLDivElement>();

  useEffect(() => {
    const v = videoRef.current;
    if (!v || scrub === null) return;
    const t = Math.max(0, Math.min(durationMs / 1000 - 0.05, (scrub * durationMs) / 1000));
    if (v.readyState >= 1 && Number.isFinite(t)) v.currentTime = t;
  }, [scrub, durationMs]);

  const src =
    project.kind === "video"
      ? mediaUrl(project.proxy_path || project.video_path)
      : mediaUrl(project.image_path);
  const composite = project.kind === "screenshot" && needsComposite(project);
  if (sample || (composite && view.near && src && missing !== src)) {
    return (
      <div className="absolute inset-0" style={{ background: backdropCss(project.backdrop) }}>
        <CanvasThumb project={project} scrub={scrub} onMissing={() => setMissing(src)} />
      </div>
    );
  }
  const padPct = Math.min(14, (project.frame.padding / Math.max(1, project.width)) * 100 * 1.2);
  if (!src || missing === src) {
    return (
      <div className="thumb-missing" style={{ background: backdropCss(project.backdrop) }}>
        <FileX strokeWidth={1.75} aria-hidden="true" />
        <span>File missing</span>
      </div>
    );
  }
  const load = !composite && (view.near || scrub !== null);
  return (
    <div
      ref={view.ref}
      className="absolute inset-0 flex items-center justify-center"
      style={{ background: backdropCss(project.backdrop), padding: `${Math.max(5, padPct)}%` }}
    >
      {!load ? null : project.kind === "video" ? (
        <video
          ref={videoRef}
          src={`${src}#t=0.5`}
          width={project.width}
          height={project.height}
          muted
          preload={scrub === null ? "metadata" : "auto"}
          playsInline
          className="thumb-media"
          onError={() => setMissing(src)}
        />
      ) : (
        <img
          src={src}
          alt=""
          width={project.width}
          height={project.height}
          loading="lazy"
          decoding="async"
          draggable={false}
          className="thumb-media"
          onError={() => setMissing(src)}
        />
      )}
    </div>
  );
});
