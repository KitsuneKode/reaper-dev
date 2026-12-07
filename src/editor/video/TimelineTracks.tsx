import {
  Captions,
  EyeOff,
  Focus,
  Mic,
  Music,
  RotateCcw,
  Scissors,
  Video,
  ZoomIn,
} from "lucide-react";
import {
  type ComponentProps,
  type CSSProperties,
  type KeyboardEvent,
  memo,
  type PointerEvent,
  type ReactNode,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { cn } from "@/lib/utils";
import { Hint } from "../../components/hint";
import { formatTimecode, sourceToOutputMs } from "../../lib/spring";
import type {
  CaptionCue,
  ChapterMarker,
  MonitorSwitch,
  SpeedRamp,
  VideoAnnotation,
  VideoTrimRange,
  VoiceOverClip,
  WebcamKeyframe,
  WebcamLayoutMode,
  ZoomKeyframe,
} from "../../lib/types";
import { LiveWaveform } from "@/components/ui/live-waveform";
import { type TakeActions, TakeMenu } from "./TakeMenu";
import {
  activeTakes,
  takeLabel,
  takeLanes,
  takeLength,
  takeName,
  takeSpan,
  takesInGroup,
  trimTakeEdge,
} from "./voiceover";
import { TL_ZOOM_MAX, VIDEO_TRACK_H, WAVE_H } from "./constants";
import { type FilmSprite, spriteTileAt, spriteTileStyle } from "./media";
import { activeAt, type Redaction } from "./redactions";
import { markCutAway, MIN_MARK_MS } from "./redactionPlacement";
import { REDACT_OPTIONS } from "../screenshot/constants";
import {
  type BlockDragMode,
  buildRuler,
  clampRangeDrag,
  filmTiles,
  filmTileWidth,
  groupDenseRanges,
  MIN_ZOOM_MS,
  nudgeRange,
  pctOf,
  rulerLabel,
} from "./timeline";

export interface TrackGeometry {
  totalDur: number;
  trackWidth: number;
  trimStartPx: number;
  trimWidthPx: number;
}

export interface RangeDragConfig {
  msAtClientX: (clientX: number) => number;
  boundStart: number;
  boundEnd: number;
  snapTargets: () => readonly number[];
  onSnapChange: (ms: number | null) => void;
  onGrab: () => void;
}

interface RangeBlockDrag {
  id: number;
  mode: BlockDragMode;
  downX: number;
  origStart: number;
  origEnd: number;
  moved: boolean;
  start: number;
  end: number;
  targets: readonly number[];
}

function detectDragMode(e: PointerEvent<HTMLButtonElement>): BlockDragMode {
  const r = e.currentTarget.getBoundingClientRect();
  if (r.width < 20) return "move";
  const localX = e.clientX - r.left;
  if (localX <= 7) return "start";
  if (localX >= r.width - 7) return "end";
  return "move";
}

type RangeBlockProps = Omit<
  ComponentProps<"button">,
  "className" | "children" | "style" | "type"
> & {
  className: string;
  startMs: number;
  endMs: number;
  minDur: number;
  totalDur: number;
  trackWidth: number;
  dragConfig: RangeDragConfig;
  ariaLabel: string;
  ariaPressed?: boolean;
  minWidthPx?: number;
  onActivate?: () => void;
  onCommit: (start: number, end: number) => void;
  children: ReactNode;
};

function RangeBlock({
  className,
  startMs,
  endMs,
  minDur,
  totalDur,
  trackWidth,
  dragConfig,
  ariaLabel,
  ariaPressed,
  minWidthPx = 22,
  onActivate,
  onCommit,
  children,
  onClick: forwardedClick,
  onKeyDown: forwardedKeyDown,
  onPointerDown: forwardedPointerDown,
  onPointerMove: forwardedPointerMove,
  onPointerUp: forwardedPointerUp,
  onPointerCancel: forwardedPointerCancel,
  onLostPointerCapture: forwardedLostCapture,
  onPointerLeave: forwardedPointerLeave,
  ...rest
}: RangeBlockProps) {
  const dragRef = useRef<RangeBlockDrag | null>(null);
  const [preview, setPreview] = useState<{ start: number; end: number } | null>(null);
  const [edgeHover, setEdgeHover] = useState(false);

  const curStart = preview?.start ?? startMs;
  const curEnd = preview?.end ?? endMs;
  const snapThresholdMs = Math.max(80, (8 / Math.max(1, trackWidth)) * totalDur);

  const finishDrag = (e: PointerEvent<HTMLButtonElement>, cancelled: boolean) => {
    const drag = dragRef.current;
    if (drag?.id !== e.pointerId) return;
    dragRef.current = null;
    dragConfig.onSnapChange(null);
    setPreview(null);
    if (cancelled) return;
    if (!drag.moved) {
      onActivate?.();
    } else if (drag.start !== drag.origStart || drag.end !== drag.origEnd) {
      onCommit(drag.start, drag.end);
    }
  };

  const nudge = (e: KeyboardEvent<HTMLButtonElement>) => {
    const res = nudgeRange(e, startMs, endMs, minDur, dragConfig.boundStart, dragConfig.boundEnd);
    if (!res) return;
    e.preventDefault();
    e.stopPropagation();
    if (res.start !== startMs || res.end !== endMs) onCommit(res.start, res.end);
  };

  return (
    <button
      {...rest}
      type="button"
      className={className}
      data-arrow-keys=""
      aria-pressed={ariaPressed}
      aria-label={ariaLabel}
      data-dragging={preview ? "true" : undefined}
      aria-keyshortcuts="ArrowLeft ArrowRight Shift+ArrowLeft Shift+ArrowRight Control+ArrowLeft Control+ArrowRight Alt+ArrowLeft Alt+ArrowRight"
      style={{
        left: pctOf(curStart, totalDur),
        width: `max(${minWidthPx}px, ${pctOf(Math.max(1, curEnd - curStart), totalDur)})`,
        cursor: edgeHover ? "ew-resize" : undefined,
      }}
      onClick={(e) => {
        forwardedClick?.(e);
        if (e.detail === 0) onActivate?.();
      }}
      onKeyDown={(e) => {
        forwardedKeyDown?.(e);
        nudge(e);
      }}
      onPointerDown={(e) => {
        forwardedPointerDown?.(e);
        if (e.button !== 0) return;
        e.stopPropagation();
        e.currentTarget.setPointerCapture(e.pointerId);
        dragRef.current = {
          id: e.pointerId,
          mode: detectDragMode(e),
          downX: e.clientX,
          origStart: startMs,
          origEnd: endMs,
          moved: false,
          start: startMs,
          end: endMs,
          targets: dragConfig.snapTargets().filter((t) => t !== startMs && t !== endMs),
        };
        dragConfig.onGrab();
      }}
      onPointerMove={(e) => {
        forwardedPointerMove?.(e);
        const drag = dragRef.current;
        if (drag?.id !== e.pointerId) {
          setEdgeHover(detectDragMode(e) !== "move");
          return;
        }
        const dx = e.clientX - drag.downX;
        if (!drag.moved && Math.abs(dx) < 3) return;
        drag.moved = true;
        const deltaMs = dragConfig.msAtClientX(e.clientX) - dragConfig.msAtClientX(drag.downX);
        const res = clampRangeDrag(
          drag.mode,
          drag.origStart,
          drag.origEnd,
          deltaMs,
          minDur,
          dragConfig.boundStart,
          dragConfig.boundEnd,
          drag.targets,
          snapThresholdMs,
        );
        drag.start = res.start;
        drag.end = res.end;
        dragConfig.onSnapChange(res.snapMs);
        setPreview({ start: res.start, end: res.end });
      }}
      onPointerUp={(e) => {
        forwardedPointerUp?.(e);
        finishDrag(e, false);
      }}
      onPointerCancel={(e) => {
        forwardedPointerCancel?.(e);
        finishDrag(e, true);
      }}
      onLostPointerCapture={(e) => {
        forwardedLostCapture?.(e);
        finishDrag(e, true);
      }}
      onPointerLeave={(e) => {
        forwardedPointerLeave?.(e);
        setEdgeHover(false);
      }}
    >
      <span className="ve-block-edge is-start pointer-events-none" aria-hidden="true" />
      {children}
      <span className="ve-block-edge is-end pointer-events-none" aria-hidden="true" />
    </button>
  );
}

export const TimelineRuler = memo(function TimelineRuler({
  totalDur,
  trackWidth,
  chapters,
  switches,
  transitionMs,
}: {
  totalDur: number;
  trackWidth: number;
  chapters: ChapterMarker[];
  switches: MonitorSwitch[];
  transitionMs: number;
}) {
  const ruler = useMemo(() => buildRuler(totalDur, trackWidth), [totalDur, trackWidth]);
  return (
    <div className="ve-ruler" aria-hidden="true">
      <svg className="ve-ruler-ticks" width={trackWidth} height={24} aria-hidden="true">
        <path d={ruler.minorD} className="ve-tick-minor" shapeRendering="crispEdges" />
        <path d={ruler.majorD} className="ve-tick-major" shapeRendering="crispEdges" />
      </svg>
      {ruler.labels.map((t) => (
        <span
          key={t}
          className="ve-ruler-label mono tnum"
          style={{ left: `calc(${pctOf(t, totalDur)} + 4px)` }}
        >
          {rulerLabel(t)}
        </span>
      ))}
      {chapters.slice(1).map((ch) => (
        <Hint key={ch.t_ms} label={ch.title}>
          <span className="ve-ruler-chapter" style={{ left: pctOf(ch.t_ms, totalDur) }} />
        </Hint>
      ))}
      {switches.map((sw) => (
        <Hint
          key={`m-${sw.t_ms}`}
          label={`${sw.from_monitor} → ${sw.to_monitor} at ${formatTimecode(sw.t_ms)}`}
        >
          <span
            className="ve-ruler-monitor"
            style={{
              left: pctOf(sw.t_ms, totalDur),
              width: `max(4px, ${pctOf(transitionMs, totalDur)})`,
            }}
          />
        </Hint>
      ))}
    </div>
  );
});

/** Black boxes over a tile wherever a redaction is active at the moment it shows. */
function TileRedactions({ list }: { list: readonly Redaction[] }) {
  return list.map((r) => (
    <span
      key={r.id}
      className="absolute bg-redact"
      style={{
        left: `${r.rect[0] * 100}%`,
        top: `${r.rect[1] * 100}%`,
        width: `${(r.rect[2] - r.rect[0]) * 100}%`,
        height: `${(r.rect[3] - r.rect[1]) * 100}%`,
      }}
    />
  ));
}

function FilmStrip({
  tiles,
  sprite,
  tileW,
  prefix,
  className,
  style,
  redactions,
}: {
  tiles: (number | null)[];
  sprite: FilmSprite | null;
  tileW: number;
  prefix: string;
  className: string;
  style?: CSSProperties;
  redactions: readonly Redaction[];
}) {
  return (
    <div className={className} style={style} aria-hidden="true">
      {tiles.map((tile, i) => (
        <span
          key={`${prefix}-${Math.round((i / Math.max(1, tiles.length)) * 10000)}`}
          className="ve-film-tile relative overflow-hidden"
          style={{
            width: tileW,
            ...(sprite && tile !== null ? spriteTileStyle(sprite, tile, tileW, VIDEO_TRACK_H) : {}),
          }}
        >
          {sprite && tile !== null && redactions.length > 0 && (
            <TileRedactions list={activeAt(redactions, tile * sprite.intervalMs)} />
          )}
        </span>
      ))}
    </div>
  );
}

type TrimSide = "start" | "end";

const TRIM_COPY: Record<TrimSide, { label: string; title: string; className: string }> = {
  start: {
    label: "Trim start",
    title: "Drag to trim the start (I sets it at the playhead)",
    className: "ve-trim is-start",
  },
  end: {
    label: "Trim end",
    title: "Drag to trim the end (O sets it at the playhead)",
    className: "ve-trim is-end",
  },
};

export interface TrimHandlers {
  msAtClientX: (clientX: number) => number;
  onPreview: (side: TrimSide, ms: number) => void;
  onCommit: (side: TrimSide, ms: number) => void;
  onCancel: () => void;
  onNudge: (side: TrimSide, stepMs: number) => void;
  onGrab: () => void;
}

interface TrimDrag {
  id: number;
  ms: number | null;
}

function TrimHandle({
  side,
  ms,
  handlers,
}: {
  side: TrimSide;
  ms: number;
  handlers: TrimHandlers;
}) {
  const dragRef = useRef<TrimDrag | null>(null);
  const copy = TRIM_COPY[side];
  const release = (e: PointerEvent<HTMLButtonElement>) => {
    const drag = dragRef.current;
    if (drag?.id !== e.pointerId) return;
    dragRef.current = null;
    if (drag.ms === null) handlers.onCancel();
    else handlers.onCommit(side, drag.ms);
  };
  const cancel = (e: PointerEvent<HTMLButtonElement>) => {
    if (dragRef.current?.id !== e.pointerId) return;
    dragRef.current = null;
    handlers.onCancel();
  };
  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
    e.preventDefault();
    e.stopPropagation();
    handlers.onNudge(side, (e.shiftKey ? 1000 : 100) * (e.key === "ArrowRight" ? 1 : -1));
  };
  return (
    <Hint label={copy.title}>
      <button
        type="button"
        className={copy.className}
        aria-label={`${copy.label} ${formatTimecode(ms)}. Arrow keys nudge.`}
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.stopPropagation();
          e.currentTarget.setPointerCapture(e.pointerId);
          dragRef.current = { id: e.pointerId, ms: null };
          handlers.onGrab();
        }}
        onPointerMove={(e) => {
          const drag = dragRef.current;
          if (drag?.id !== e.pointerId) return;
          drag.ms = handlers.msAtClientX(e.clientX);
          handlers.onPreview(side, drag.ms);
        }}
        onPointerUp={release}
        onPointerCancel={cancel}
        onLostPointerCapture={cancel}
        onKeyDown={onKeyDown}
      />
    </Hint>
  );
}

const RAMP_CYCLE = [1.5, 2, 3, 4];

function nextRampSpeed(cur: number): number {
  const idx = RAMP_CYCLE.findIndex((v) => Math.abs(v - cur) < 0.1);
  return RAMP_CYCLE[(idx + 1) % RAMP_CYCLE.length] ?? 2;
}

export const VideoTrackRow = memo(function VideoTrackRow({
  width,
  height,
  trim,
  geo,
  filmstrip,
  switches,
  handlers,
  dragConfig,
  onRestoreCut,
  onUpdateCut,
  onUpdateRamp,
  redactions,
}: {
  redactions: readonly Redaction[];
  width: number;
  height: number;
  trim: VideoTrimRange;
  geo: TrackGeometry;
  filmstrip: FilmSprite | null;
  switches: MonitorSwitch[];
  handlers: TrimHandlers;
  dragConfig: RangeDragConfig;
  onRestoreCut: (idx: number) => void;
  onUpdateCut: (idx: number, startMs: number, endMs: number) => void;
  onUpdateRamp: (id: string, patch: Partial<SpeedRamp>) => void;
}) {
  const { totalDur, trackWidth, trimStartPx, trimWidthPx } = geo;
  const tileW = filmTileWidth(width, height);
  const tiles = useMemo(
    () =>
      filmTiles(
        trackWidth,
        tileW,
        totalDur,
        filmstrip ? (ms) => spriteTileAt(filmstrip, ms) : null,
      ),
    [trackWidth, tileW, totalDur, filmstrip],
  );
  return (
    <div
      className="ve-track ve-track-video"
      role="group"
      aria-label="Video track"
      data-menu-track="video"
    >
      <FilmStrip
        tiles={tiles}
        sprite={filmstrip}
        tileW={tileW}
        prefix="ghost"
        className="ve-film is-ghost"
        redactions={redactions}
      />
      <div className="ve-clip" style={{ left: trimStartPx, width: trimWidthPx }}>
        <FilmStrip
          tiles={tiles}
          sprite={filmstrip}
          tileW={tileW}
          prefix="clip"
          redactions={redactions}
          className="ve-film"
          style={{ width: trackWidth, transform: `translate3d(${-trimStartPx}px,0,0)` }}
        />
        <TrimHandle side="start" ms={trim.start_ms} handlers={handlers} />
        <TrimHandle side="end" ms={trim.end_ms} handlers={handlers} />
      </div>
      {switches.map((sw) => (
        <span
          key={`mv-${sw.t_ms}`}
          className="ve-monitor-mark"
          style={{ left: pctOf(sw.t_ms, totalDur) }}
          aria-hidden="true"
        >
          <span className="ve-monitor-label">{sw.to_monitor}</span>
        </span>
      ))}
      {trim.cuts.map(([c0, c1], idx) => (
        <Hint
          key={`${c0}-${c1}`}
          label={`Cut segment (${formatTimecode(c0)}–${formatTimecode(c1)}) · drag edges to resize · click to restore`}
        >
          <RangeBlock
            data-menu-kind="cut"
            data-menu-id={idx}
            className="ve-cut"
            startMs={c0}
            endMs={c1}
            minDur={200}
            totalDur={totalDur}
            trackWidth={trackWidth}
            dragConfig={dragConfig}
            minWidthPx={14}
            ariaLabel={`Cut segment ${formatTimecode(c0)} to ${formatTimecode(c1)}. Drag edges to resize, click to restore.`}
            onActivate={() => onRestoreCut(idx)}
            onCommit={(startMs, endMs) => onUpdateCut(idx, startMs, endMs)}
          >
            <RotateCcw strokeWidth={1.75} />
          </RangeBlock>
        </Hint>
      ))}
      {(trim.speed_ramps ?? []).map((r) => (
        <Hint
          key={r.id}
          label={`Speed ramp ${r.speed}× (${formatTimecode(r.start_ms)}–${formatTimecode(r.end_ms)}) · drag to move/resize · click to cycle speed`}
        >
          <RangeBlock
            data-menu-kind="ramp"
            data-menu-id={r.id}
            className="ve-ramp-pill"
            startMs={r.start_ms}
            endMs={r.end_ms}
            minDur={250}
            totalDur={totalDur}
            trackWidth={trackWidth}
            dragConfig={dragConfig}
            minWidthPx={28}
            ariaLabel={`Speed ramp ${r.speed}× at ${formatTimecode(r.start_ms)}. Click to cycle speed, drag to move or resize.`}
            onActivate={() => onUpdateRamp(r.id, { speed: nextRampSpeed(r.speed) })}
            onCommit={(start_ms, end_ms) => onUpdateRamp(r.id, { start_ms, end_ms })}
          >
            <span className="tnum">{r.speed}×</span>
          </RangeBlock>
        </Hint>
      ))}
    </div>
  );
});

export const AudioTrackRow = memo(function AudioTrackRow({
  label,
  geo,
  wave,
  muted,
  cuts,
  quietSpans,
  onCutQuiet,
  onZoomToRange,
}: {
  label: string;
  geo: TrackGeometry;
  wave: { d: string; w: number } | null;
  muted: boolean;
  cuts: [number, number][];
  quietSpans: [number, number][];
  onCutQuiet: (startMs: number, endMs: number) => void;
  onZoomToRange?: (startMs: number, endMs: number) => void;
}) {
  const quietGroups = useMemo(() => {
    const pxPerMs = geo.trackWidth / Math.max(1, geo.totalDur);
    const items = quietSpans.map(([start_ms, end_ms]) => ({ start_ms, end_ms }));
    return groupDenseRanges(items, pxPerMs, 24, 96);
  }, [geo.totalDur, geo.trackWidth, quietSpans]);

  return (
    <div
      className="ve-track ve-track-audio"
      role="group"
      aria-label="Voice and system audio track"
      data-menu-track="audio"
    >
      <div
        className="ve-audio-pill"
        data-muted={muted ? "true" : "false"}
        style={{ left: geo.trimStartPx, width: geo.trimWidthPx }}
      >
        <span className="ve-pill-head">
          <span className="ve-pill-icon">
            <Mic strokeWidth={1.75} aria-hidden="true" />
          </span>
          <span className="truncate">{label}</span>
        </span>
        {wave && (
          <svg
            className="ve-wave"
            viewBox={`0 0 ${wave.w} ${WAVE_H}`}
            preserveAspectRatio="none"
            aria-hidden="true"
          >
            <path d={wave.d} />
          </svg>
        )}
      </div>
      {quietGroups.map((g) => {
        const only = g.items[0];
        if (g.items.length === 1 && only) {
          const q0 = only.start_ms;
          const q1 = only.end_ms;
          return (
            <span
              key={`q-${q0}-${q1}`}
              className="ve-quiet-span"
              data-menu-kind="quiet"
              data-menu-id={`${q0}-${q1}`}
              style={{
                left: pctOf(q0, geo.totalDur),
                width: `max(6px, ${pctOf(q1 - q0, geo.totalDur)})`,
              }}
            >
              <Hint label={`Quiet pause (${((q1 - q0) / 1000).toFixed(1)}s) · click to cut`}>
                <button
                  type="button"
                  className="ve-quiet-cut"
                  aria-label={`Cut quiet pause ${formatTimecode(q0)} to ${formatTimecode(q1)}`}
                  onClick={(e) => {
                    e.stopPropagation();
                    onCutQuiet(q0, q1);
                  }}
                >
                  <Scissors strokeWidth={1.75} aria-hidden="true" />
                </button>
              </Hint>
            </span>
          );
        }
        const totalQuietS =
          g.items.reduce((acc, it) => acc + Math.max(0, it.end_ms - it.start_ms), 0) / 1000;
        return (
          <Hint
            key={`qg-${g.startMs}-${g.endMs}`}
            label={`${g.items.length} quiet pauses (${totalQuietS.toFixed(1)}s total) · click to zoom in`}
          >
            <button
              type="button"
              className="ve-quiet-group tnum"
              aria-label={`${g.items.length} quiet pauses from ${formatTimecode(g.startMs)} to ${formatTimecode(g.endMs)}. Click to zoom in.`}
              style={{
                left: pctOf(g.startMs, geo.totalDur),
                width: `max(30px, ${pctOf(g.endMs - g.startMs, geo.totalDur)})`,
              }}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => {
                e.stopPropagation();
                onZoomToRange?.(g.startMs, g.endMs);
              }}
            >
              <Scissors strokeWidth={1.75} aria-hidden="true" />
              <span>×{g.items.length}</span>
            </button>
          </Hint>
        );
      })}
      {cuts.map(([c0, c1]) => (
        <span
          key={`a-${c0}-${c1}`}
          className="ve-cut-shade"
          style={{ left: pctOf(c0, geo.totalDur), width: pctOf(c1 - c0, geo.totalDur) }}
        />
      ))}
    </div>
  );
});

export const ZoomTrackRow = memo(function ZoomTrackRow({
  zooms,
  geo,
  musicName,
  ducked,
  selectedId,
  dragConfig,
  tlZoom,
  onSelect,
  onClear,
  onUpdateRange,
  onAddAt,
  onZoomToRanges,
}: {
  zooms: ZoomKeyframe[];
  geo: TrackGeometry;
  musicName: string;
  ducked: boolean;
  selectedId: string | null;
  dragConfig: RangeDragConfig;
  tlZoom: number;
  onSelect: (z: ZoomKeyframe) => void;
  onClear: () => void;
  onUpdateRange: (id: string, startMs: number, endMs: number) => void;
  onAddAt: (ms: number) => void;
  onZoomToRanges: (startMs: number, endMs: number, firstId: string) => void;
}) {
  const pxPerMs = geo.trackWidth / Math.max(1, geo.totalDur);
  const groups = useMemo(
    () =>
      tlZoom < TL_ZOOM_MAX
        ? groupDenseRanges(zooms, pxPerMs)
        : zooms.map((z) => ({ items: [z], startMs: z.start_ms, endMs: z.end_ms })),
    [zooms, pxPerMs, tlZoom],
  );
  const single = (z: ZoomKeyframe) => {
    const Icon = z.auto ? Focus : ZoomIn;
    return (
      <RangeBlock
        key={z.id}
        data-range-id={z.id}
        data-menu-kind="zoom"
        data-menu-id={z.id}
        className="ve-zoom-pill"
        startMs={z.start_ms}
        endMs={z.end_ms}
        minDur={MIN_ZOOM_MS}
        totalDur={geo.totalDur}
        trackWidth={geo.trackWidth}
        dragConfig={dragConfig}
        ariaPressed={z.id === selectedId}
        ariaLabel={`${z.auto ? "Auto zoom" : "Zoom"} ${z.scale.toFixed(1)}× from ${formatTimecode(z.start_ms)} to ${formatTimecode(z.end_ms)}. Drag to move, drag an edge to resize, arrow keys nudge, Enter opens its settings.`}
        onActivate={() => onSelect(z)}
        onCommit={(s, e) => onUpdateRange(z.id, s, e)}
      >
        <Icon strokeWidth={1.75} aria-hidden="true" />
        <span className="tnum">{z.scale.toFixed(1)}×</span>
      </RangeBlock>
    );
  };
  return (
    <div
      className="ve-track ve-track-zoom"
      data-tour="zooms"
      data-music={musicName ? "true" : "false"}
      data-menu-track="zoom"
      role="group"
      aria-label="Zoom and music track"
      onPointerDown={(e) => {
        if (e.target !== e.currentTarget) return;
        if (e.detail === 2) {
          e.stopPropagation();
          onAddAt(dragConfig.msAtClientX(e.clientX));
        } else {
          onClear();
        }
      }}
    >
      {zooms.length === 0 && !musicName && (
        <span className="ve-track-hint">Press Z or double-click to add a zoom</span>
      )}
      {musicName && (
        <Hint label={`${musicName}${ducked ? " · auto-ducked under voice" : ""}`}>
          <span
            className="ve-music"
            data-ducked={ducked ? "true" : "false"}
            style={{ left: geo.trimStartPx, width: geo.trimWidthPx }}
          >
            <Music strokeWidth={1.75} aria-hidden="true" />
          </span>
        </Hint>
      )}
      {groups.flatMap((g) => {
        const first = g.items[0];
        if (!first) return [];
        if (g.items.length === 1 || g.items.some((z) => z.id === selectedId)) {
          return g.items.map(single);
        }
        const span = Math.max(1, g.endMs - g.startMs);
        return [
          <Hint key={`group-${first.id}`} label="Zoom to these ranges">
            <button
              type="button"
              className="ve-zoom-group"
              aria-label={`${g.items.length} zooms from ${formatTimecode(g.startMs)} to ${formatTimecode(g.endMs)}, too close to pick apart at this scale. Press Enter to zoom the timeline to them.`}
              style={{
                left: pctOf(g.startMs, geo.totalDur),
                width: `max(22px, ${pctOf(span, geo.totalDur)})`,
              }}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={() => onZoomToRanges(g.startMs, g.endMs, first.id)}
            >
              {g.items.map((z) => (
                <span
                  key={z.id}
                  className="ve-zoom-group-mark"
                  aria-hidden="true"
                  style={{
                    left: `${((z.start_ms - g.startMs) / span) * 100}%`,
                    width: `max(1px, ${((z.end_ms - z.start_ms) / span) * 100}%)`,
                  }}
                />
              ))}
              <span className="ve-zoom-group-count tnum">{g.items.length}</span>
            </button>
          </Hint>,
        ];
      })}
    </div>
  );
});

const CAM_MODES: readonly WebcamLayoutMode[] = ["bubble", "fullscreen", "split", "hidden"];
const CAM_MODE_LABEL: Record<WebcamLayoutMode, string> = {
  bubble: "Bubble",
  fullscreen: "Full",
  split: "Split",
  hidden: "Hidden",
};

export const OverlayTrackRow = memo(function OverlayTrackRow({
  captions,
  webcamKeyframes,
  geo,
  dragConfig,
  onSeek,
  onUpdateCaptionRange,
  onUpdateWebcamRange,
  onSetWebcamMode,
}: {
  captions: readonly CaptionCue[];
  webcamKeyframes: readonly WebcamKeyframe[];
  geo: TrackGeometry;
  dragConfig: RangeDragConfig;
  onSeek: (ms: number) => void;
  onUpdateCaptionRange: (id: string, startMs: number, endMs: number) => void;
  onUpdateWebcamRange: (id: string, startMs: number, endMs: number) => void;
  onSetWebcamMode: (id: string, mode: WebcamLayoutMode) => void;
}) {
  const [selectedCam, setSelectedCam] = useState<string | null>(null);
  const [layoutFor, setLayoutFor] = useState<string | null>(null);
  const pillRefs = useRef(new Map<string, HTMLButtonElement>());
  const layoutsRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (layoutFor) layoutsRef.current?.querySelector<HTMLElement>('[aria-checked="true"]')?.focus();
  }, [layoutFor]);
  if (captions.length === 0 && webcamKeyframes.length === 0) return null;
  const editing = webcamKeyframes.find((kf) => kf.id === layoutFor) ?? null;
  const closeLayouts = (refocus: boolean) => {
    const id = layoutFor;
    setLayoutFor(null);
    if (refocus && id) pillRefs.current.get(id)?.focus();
  };
  return (
    <div
      className={cn(
        "ve-track ve-track-overlay",
        captions.length > 0 && webcamKeyframes.length > 0 && "is-split",
      )}
      role="group"
      aria-label="Captions and camera keyframes"
      data-menu-track="overlay"
    >
      {webcamKeyframes.map((kf) => (
        <Hint
          key={kf.id}
          label={`Camera ${kf.mode} (${formatTimecode(kf.start_ms)}–${formatTimecode(kf.end_ms)}) · drag to retime`}
        >
          <RangeBlock
            ref={(el) => {
              if (el) pillRefs.current.set(kf.id, el);
              else pillRefs.current.delete(kf.id);
            }}
            data-menu-kind="camera"
            data-menu-id={kf.id}
            className="ve-cam-pill"
            startMs={kf.start_ms}
            endMs={kf.end_ms}
            minDur={300}
            totalDur={geo.totalDur}
            trackWidth={geo.trackWidth}
            dragConfig={dragConfig}
            ariaPressed={kf.id === selectedCam}
            ariaLabel={`Camera ${CAM_MODE_LABEL[kf.mode]} from ${formatTimecode(kf.start_ms)} to ${formatTimecode(kf.end_ms)}. ${kf.id === selectedCam ? "Enter changes its layout." : "Enter selects it."}`}
            onActivate={() => {
              if (kf.id === selectedCam) {
                setLayoutFor(kf.id);
                return;
              }
              setSelectedCam(kf.id);
              onSeek(kf.start_ms);
            }}
            onCommit={(s, e) => onUpdateWebcamRange(kf.id, s, e)}
          >
            <Video strokeWidth={1.75} className="size-3 shrink-0" aria-hidden="true" />
            <span className="truncate">{CAM_MODE_LABEL[kf.mode]}</span>
          </RangeBlock>
        </Hint>
      ))}
      {editing && (
        <div
          ref={layoutsRef}
          className="ve-cam-layouts"
          role="radiogroup"
          tabIndex={-1}
          aria-label={`Layout from ${formatTimecode(editing.start_ms)} to ${formatTimecode(editing.end_ms)}`}
          style={{ left: pctOf(editing.start_ms, geo.totalDur) }}
          onPointerDown={(e) => e.stopPropagation()}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.preventDefault();
              e.stopPropagation();
              closeLayouts(true);
            }
          }}
          onBlur={(e) => {
            if (!e.currentTarget.contains(e.relatedTarget)) closeLayouts(false);
          }}
        >
          {CAM_MODES.map((mode) => (
            <button
              key={mode}
              type="button"
              role="radio"
              aria-checked={editing.mode === mode}
              onClick={() => {
                if (mode !== editing.mode) onSetWebcamMode(editing.id, mode);
                closeLayouts(true);
              }}
            >
              {CAM_MODE_LABEL[mode]}
            </button>
          ))}
        </div>
      )}
      {captions.map((c) => (
        <Hint
          key={c.id}
          label={`Caption: ${c.text || "(empty)"} (${formatTimecode(c.start_ms)}–${formatTimecode(c.end_ms)}) · drag to retime`}
        >
          <RangeBlock
            data-menu-kind="caption"
            data-menu-id={c.id}
            className="ve-cap-pill"
            startMs={c.start_ms}
            endMs={c.end_ms}
            minDur={200}
            totalDur={geo.totalDur}
            trackWidth={geo.trackWidth}
            dragConfig={dragConfig}
            ariaLabel={`Caption at ${formatTimecode(c.start_ms)}: ${c.text}`}
            onActivate={() => onSeek(c.start_ms)}
            onCommit={(s, e) => onUpdateCaptionRange(c.id, s, e)}
          >
            <Captions strokeWidth={1.75} className="size-3 shrink-0" aria-hidden="true" />
            <span className="truncate">{c.text || "Caption"}</span>
          </RangeBlock>
        </Hint>
      ))}
    </div>
  );
});

const redactLabel = (m: VideoAnnotation) =>
  REDACT_OPTIONS.find((o) => o.value === (m.redact_style ?? "pixelate"))?.label ?? "Pixelate";

/**
 * The marks lane: one block per hidden region, the same height empty or full. Drag a block
 * to retime it, an edge to trim it; Enter or a click selects it.
 */
export const MarksTrackRow = memo(function MarksTrackRow({
  marks,
  trim,
  geo,
  selectedId,
  dragConfig,
  onSelect,
  onUpdateRange,
  onAddAt,
}: {
  marks: readonly VideoAnnotation[];
  trim: VideoTrimRange;
  geo: TrackGeometry;
  selectedId: string | null;
  dragConfig: RangeDragConfig;
  onSelect: (id: string | null) => void;
  onUpdateRange: (id: string, startMs: number, endMs: number) => void;
  onAddAt: (ms: number) => void;
}) {
  const regions = marks.filter((m) => m.kind === "blur");
  return (
    <div
      className="ve-track ve-track-marks"
      role="group"
      aria-label="Hidden regions"
      data-menu-track="marks"
      onPointerDown={(e) => {
        if (e.target !== e.currentTarget) return;
        if (e.detail === 2) {
          e.stopPropagation();
          onAddAt(dragConfig.msAtClientX(e.clientX));
        } else {
          onSelect(null);
        }
      }}
    >
      {regions.length === 0 && (
        <span className="ve-track-hint">Press H or double-click to hide a region</span>
      )}
      {regions.map((m) => {
        const cut = markCutAway(trim, m.start_ms, m.end_ms);
        const label = redactLabel(m);
        return (
          <Hint
            key={m.id}
            label={
              cut
                ? "Cut from the export"
                : `${label} (${formatTimecode(m.start_ms)}–${formatTimecode(m.end_ms)}) · drag to retime`
            }
          >
            <RangeBlock
              data-range-id={m.id}
              data-menu-kind="mark"
              data-menu-id={m.id}
              data-cut={cut ? "true" : undefined}
              className="ve-mark-pill"
              startMs={m.start_ms}
              endMs={m.end_ms}
              minDur={MIN_MARK_MS}
              totalDur={geo.totalDur}
              trackWidth={geo.trackWidth}
              dragConfig={dragConfig}
              ariaPressed={m.id === selectedId}
              ariaLabel={`Hidden region, ${label.toLowerCase()}, from ${formatTimecode(m.start_ms)} to ${formatTimecode(m.end_ms)}${cut ? ", cut from the export" : ""}. Drag to move, drag an edge to resize, arrow keys nudge, Enter selects it.`}
              onActivate={() => onSelect(m.id)}
              onCommit={(s, e) => onUpdateRange(m.id, s, e)}
            >
              <EyeOff strokeWidth={1.75} className="size-3 shrink-0" aria-hidden="true" />
              <span className="truncate">{label}</span>
            </RangeBlock>
          </Hint>
        );
      })}
    </div>
  );
});

/** Narrower than this, a take pill has no room for its trim edges. */
const TAKE_EDGES_MIN_PX = 28;

function TakeTrimEdge({
  side,
  clip,
  name,
  trim,
  dragConfig,
  onDraft,
  onTrim,
}: {
  side: "start" | "end";
  clip: VoiceOverClip;
  name: string;
  trim: VideoTrimRange;
  dragConfig: RangeDragConfig;
  onDraft: (draft: VoiceOverClip | null) => void;
  onTrim: (next: VoiceOverClip) => void;
}) {
  const drag = useRef<{ id: number; downX: number; moved: boolean; next: VoiceOverClip } | null>(
    null,
  );
  const span = takeSpan(clip, trim);
  const edgeMs = side === "start" ? span.outStart : span.outEnd;
  const inMs = clip.in_ms ?? 0;
  const fileMs = side === "start" ? inMs : inMs + takeLength(clip);
  const outputAt = (clientX: number) => sourceToOutputMs(dragConfig.msAtClientX(clientX), trim);
  const finish = (keep: boolean) => {
    const d = drag.current;
    drag.current = null;
    onDraft(null);
    if (keep && d?.moved) onTrim(d.next);
  };
  return (
    <div
      role="slider"
      tabIndex={0}
      className={`ve-block-edge is-${side} ve-vo-edge`}
      aria-label={side === "start" ? `Start of ${name}` : `End of ${name}`}
      aria-valuemin={0}
      aria-valuemax={clip.duration_ms}
      aria-valuenow={fileMs}
      aria-valuetext={`${takeLabel(fileMs)} into the take`}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.stopPropagation();
        e.currentTarget.setPointerCapture(e.pointerId);
        drag.current = { id: e.pointerId, downX: e.clientX, moved: false, next: clip };
        dragConfig.onGrab();
      }}
      onPointerMove={(e) => {
        const d = drag.current;
        if (d?.id !== e.pointerId) return;
        if (!d.moved && Math.abs(e.clientX - d.downX) < 3) return;
        d.moved = true;
        const delta = outputAt(e.clientX) - outputAt(d.downX);
        d.next = trimTakeEdge(clip, side, edgeMs + delta, trim);
        onDraft(d.next);
      }}
      onPointerUp={(e) => {
        if (drag.current?.id === e.pointerId) finish(true);
      }}
      onPointerCancel={() => finish(false)}
      onLostPointerCapture={() => finish(false)}
      onKeyDown={(e) => {
        if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
        e.preventDefault();
        e.stopPropagation();
        const step = (e.shiftKey ? 1000 : 100) * (e.key === "ArrowRight" ? 1 : -1);
        const next = trimTakeEdge(clip, side, edgeMs + step, trim);
        if (next !== clip) onTrim(next);
      }}
    />
  );
}

function TakePill({
  clip,
  group,
  lane,
  trim,
  geo,
  dragConfig,
  actions,
}: {
  clip: VoiceOverClip;
  group: VoiceOverClip[];
  lane: number;
  trim: VideoTrimRange;
  geo: TrackGeometry;
  dragConfig: RangeDragConfig;
  actions: TakeActions;
}) {
  const [draft, setDraft] = useState<VoiceOverClip | null>(null);
  const [focusInside, setFocusInside] = useState(false);
  const span = takeSpan(draft ?? clip, trim);
  const kept = takeSpan(clip, trim);
  const keptPx = ((kept.srcEnd - kept.srcStart) / geo.totalDur) * geo.trackWidth;
  const name = takeName(clip, group.length);
  const edges = draft !== null || focusInside || keptPx >= TAKE_EDGES_MIN_PX;
  const onTrim = (next: VoiceOverClip) => actions.onTrim(clip.id, next);
  return (
    <div
      className="ve-vo-pill"
      data-lane={lane}
      data-dragging={draft ? "true" : undefined}
      style={{
        left: pctOf(span.srcStart, geo.totalDur),
        width: pctOf(Math.max(1, span.srcEnd - span.srcStart), geo.totalDur),
      }}
      onFocus={() => setFocusInside(true)}
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) setFocusInside(false);
      }}
    >
      {edges && (
        <TakeTrimEdge
          side="start"
          clip={clip}
          name={name}
          trim={trim}
          dragConfig={dragConfig}
          onDraft={setDraft}
          onTrim={onTrim}
        />
      )}
      <Mic strokeWidth={1.75} aria-hidden="true" />
      <span className="truncate">
        {name} · {takeLabel(takeLength(draft ?? clip))}
      </span>
      <TakeMenu clip={clip} group={group} actions={actions} />
      {edges && (
        <TakeTrimEdge
          side="end"
          clip={clip}
          name={name}
          trim={trim}
          dragConfig={dragConfig}
          onDraft={setDraft}
          onTrim={onTrim}
        />
      )}
    </div>
  );
}

export function VoiceOverTrackRow({
  clips,
  trim,
  geo,
  live,
  analyser,
  muted,
  dragConfig,
  actions,
}: {
  clips: VoiceOverClip[];
  trim: VideoTrimRange;
  geo: TrackGeometry;
  live: { startMs: number; lengthMs: number } | null;
  analyser: AnalyserNode | null;
  muted: boolean;
  dragConfig: RangeDragConfig;
  actions: TakeActions;
}) {
  const shown = useMemo(() => activeTakes(clips), [clips]);
  const lanes = useMemo(() => takeLanes(shown, trim), [shown, trim]);
  const liveSpan = live
    ? takeSpan({ start_ms: live.startMs, duration_ms: live.lengthMs }, trim)
    : null;
  return (
    <div
      className="ve-track ve-track-vo"
      data-menu-track="voice"
      role="group"
      aria-label="Voice-over track"
      data-lanes={[...lanes.values()].includes(1) ? "2" : "1"}
      data-muted={muted ? "true" : undefined}
    >
      {shown.map((c) => (
        <TakePill
          key={c.id}
          clip={c}
          group={takesInGroup(clips, c.id)}
          lane={lanes.get(c.id) ?? 0}
          trim={trim}
          geo={geo}
          dragConfig={dragConfig}
          actions={actions}
        />
      ))}
      {liveSpan && (
        <div
          className="ve-vo-pill"
          data-live="true"
          aria-hidden="true"
          style={{
            left: pctOf(liveSpan.srcStart, geo.totalDur),
            width: pctOf(Math.max(1, liveSpan.srcEnd - liveSpan.srcStart), geo.totalDur),
          }}
        >
          <Mic strokeWidth={1.75} />
          <LiveWaveform
            active
            analyser={analyser}
            mode="scrolling"
            className="ve-vo-wave"
            height={16}
            barWidth={2}
            barGap={1}
            barRadius={1}
            fadeEdges={false}
            historySize={120}
          />
        </div>
      )}
    </div>
  );
}
