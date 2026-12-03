import { type KeyboardEvent, memo, type PointerEvent, useMemo, useRef } from "react";
import { cn } from "@/lib/utils";
import { formatTimecode } from "../../lib/spring";
import type { ChapterMarker, VideoMask, VideoTrimRange, ZoomKeyframe } from "../../lib/types";
import { buildOverviewWavePath } from "./timelineOverview";

export interface TimelineOverviewProps {
  durationMs: number;
  playheadMs: number;
  trim: VideoTrimRange;
  zooms: ZoomKeyframe[];
  masks?: VideoMask[];
  chapters?: ChapterMarker[];
  peaks: number[] | null;
  viewportLeftPct: number;
  viewportWidthPct: number;
  onNavigateRatio: (ratio: number) => void;
  onSeekMs: (ms: number) => void;
}

interface DragSession {
  pointerId: number;
  mode: "pan" | "scrub";
  downX: number;
  grabOffset: number;
  moved: boolean;
}

const WAVE_BARS = 96;
const WAVE_W = 960;
const WAVE_H = 20;
const DRAG_SLOP_PX = 3;

const clamp01 = (v: number): number => Math.max(0, Math.min(1, v));

const spanStyle = (startMs: number, endMs: number, safeDur: number) => {
  const left = clamp01(startMs / safeDur) * 100;
  const right = clamp01(endMs / safeDur) * 100;
  return {
    left: `${left}%`,
    width: `${Math.max(0.4, right - left)}%`,
  };
};

function OverviewTrimShades({ trim, safeDur }: { trim: VideoTrimRange; safeDur: number }) {
  const startPct = clamp01(trim.start_ms / safeDur) * 100;
  const endPct = clamp01(trim.end_ms / safeDur) * 100;

  return (
    <>
      {startPct > 0.1 && (
        <div
          className="pointer-events-none absolute inset-y-0 left-0 bg-shade/70"
          style={{ width: `${startPct}%` }}
          aria-hidden="true"
        />
      )}
      {endPct < 99.9 && (
        <div
          className="pointer-events-none absolute inset-y-0 right-0 bg-shade/70"
          style={{ width: `${100 - endPct}%` }}
          aria-hidden="true"
        />
      )}
      {trim.cuts.map(([start, end]) => (
        <div
          key={`${start}-${end}`}
          className="pointer-events-none absolute inset-y-0 bg-shade/75"
          style={spanStyle(start, end, safeDur)}
          aria-hidden="true"
        />
      ))}
    </>
  );
}

function OverviewMarkers({
  zooms,
  masks,
  chapters,
  safeDur,
}: {
  zooms: ZoomKeyframe[];
  masks: VideoMask[];
  chapters: ChapterMarker[];
  safeDur: number;
}) {
  return (
    <>
      {zooms.map((z) => (
        <div
          key={z.id}
          className="pointer-events-none absolute bottom-1 h-1.5 rounded-sm bg-ve-zoom/75"
          style={spanStyle(z.start_ms, z.end_ms, safeDur)}
          aria-hidden="true"
        />
      ))}
      {masks.map((m) => (
        <div
          key={m.id}
          className={cn(
            "pointer-events-none absolute top-1 h-1 rounded-sm",
            m.kind === "highlight" ? "bg-primary/85" : "bg-danger/85",
          )}
          style={spanStyle(m.start_ms, m.end_ms, safeDur)}
          aria-hidden="true"
        />
      ))}
      {chapters.map((ch) => (
        <div
          key={`${ch.t_ms}-${ch.title}`}
          className="pointer-events-none absolute top-1.5 size-1.5 -translate-x-1/2 rounded-full bg-ink-2"
          style={{ left: `${clamp01(ch.t_ms / safeDur) * 100}%` }}
          aria-hidden="true"
        />
      ))}
    </>
  );
}

function OverviewViewportWindow({ leftPct, widthPct }: { leftPct: number; widthPct: number }) {
  if (widthPct >= 99.5) return null;
  const clampedWidth = Math.max(2, Math.min(100, widthPct));
  const clampedLeft = Math.max(0, Math.min(100 - clampedWidth, leftPct));

  return (
    <div
      className="pointer-events-none absolute inset-y-0.5 rounded-sm border border-ink-1/40 bg-ink-1/10"
      style={{ left: `${clampedLeft}%`, width: `${clampedWidth}%` }}
      aria-hidden="true"
    >
      <span className="absolute inset-y-1 left-0.5 w-0.5 rounded-full bg-ink-1/45" />
      <span className="absolute inset-y-1 right-0.5 w-0.5 rounded-full bg-ink-1/45" />
    </div>
  );
}

const EMPTY_MASKS: VideoMask[] = [];
const EMPTY_CHAPTERS: ChapterMarker[] = [];

export const TimelineOverview = memo(function TimelineOverview({
  durationMs,
  playheadMs,
  trim,
  zooms,
  masks = EMPTY_MASKS,
  chapters = EMPTY_CHAPTERS,
  peaks,
  viewportLeftPct,
  viewportWidthPct,
  onNavigateRatio,
  onSeekMs,
}: TimelineOverviewProps) {
  const dragRef = useRef<DragSession | null>(null);
  const safeDur = Math.max(1, durationMs);
  const clampedPlayhead = Math.max(0, Math.min(safeDur, playheadMs));
  const playheadPct = clamp01(clampedPlayhead / safeDur) * 100;
  const wavePath = useMemo(() => buildOverviewWavePath(peaks, WAVE_BARS, WAVE_W, WAVE_H), [peaks]);

  const ratioFromEvent = (e: PointerEvent<HTMLDivElement>): number => {
    const rect = e.currentTarget.getBoundingClientRect();
    return clamp01((e.clientX - rect.left) / Math.max(1, rect.width));
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const ratio = ratioFromEvent(e);
    const pct = ratio * 100;
    const isZoomed = viewportWidthPct < 99.5;
    const inViewport =
      isZoomed && pct >= viewportLeftPct && pct <= viewportLeftPct + viewportWidthPct;

    if (inViewport) {
      const centerRatio = (viewportLeftPct + viewportWidthPct / 2) / 100;
      dragRef.current = {
        pointerId: e.pointerId,
        mode: "pan",
        downX: e.clientX,
        grabOffset: ratio - centerRatio,
        moved: false,
      };
      return;
    }

    dragRef.current = {
      pointerId: e.pointerId,
      mode: "scrub",
      downX: e.clientX,
      grabOffset: 0,
      moved: false,
    };
    onNavigateRatio(ratio);
    onSeekMs(Math.round(ratio * durationMs));
  };

  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (drag?.pointerId !== e.pointerId) return;
    if (!drag.moved && Math.abs(e.clientX - drag.downX) > DRAG_SLOP_PX) {
      drag.moved = true;
    }
    const ratio = ratioFromEvent(e);
    if (drag.mode === "pan") {
      if (drag.moved) onNavigateRatio(clamp01(ratio - drag.grabOffset));
      return;
    }
    onNavigateRatio(ratio);
    onSeekMs(Math.round(ratio * durationMs));
  };

  const onPointerUp = (e: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (drag?.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (drag.mode === "pan" && !drag.moved) {
      const ratio = ratioFromEvent(e);
      onNavigateRatio(ratio);
      onSeekMs(Math.round(ratio * durationMs));
    }
  };

  const onPointerCancel = (e: PointerEvent<HTMLDivElement>) => {
    if (dragRef.current?.pointerId === e.pointerId) {
      dragRef.current = null;
    }
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    const step = e.shiftKey ? 5000 : 1000;
    let nextMs: number | null = null;
    if (e.key === "ArrowLeft") nextMs = clampedPlayhead - step;
    else if (e.key === "ArrowRight") nextMs = clampedPlayhead + step;
    else if (e.key === "PageDown") nextMs = clampedPlayhead - 10_000;
    else if (e.key === "PageUp") nextMs = clampedPlayhead + 10_000;
    else if (e.key === "Home") nextMs = 0;
    else if (e.key === "End") nextMs = durationMs;
    if (nextMs === null) return;
    e.preventDefault();
    const bounded = Math.max(0, Math.min(durationMs, Math.round(nextMs)));
    onSeekMs(bounded);
    onNavigateRatio(clamp01(bounded / safeDur));
  };

  return (
    <div
      role="slider"
      tabIndex={0}
      aria-label="Timeline overview"
      aria-valuemin={0}
      aria-valuemax={Math.round(durationMs)}
      aria-valuenow={Math.round(clampedPlayhead)}
      aria-valuetext={formatTimecode(clampedPlayhead)}
      className="relative h-8 w-full cursor-pointer overflow-hidden rounded-md border border-line bg-well select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60"
      style={{ touchAction: "none" }}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={onPointerCancel}
      onLostPointerCapture={onPointerCancel}
      onKeyDown={onKeyDown}
    >
      {wavePath && (
        <svg
          className="pointer-events-none absolute inset-x-0 bottom-1 h-5 w-full text-ve-voice/40"
          viewBox={`0 0 ${WAVE_W} ${WAVE_H}`}
          preserveAspectRatio="none"
          aria-hidden="true"
        >
          <path d={wavePath} fill="currentColor" />
        </svg>
      )}
      <OverviewTrimShades trim={trim} safeDur={safeDur} />
      <OverviewMarkers zooms={zooms} masks={masks} chapters={chapters} safeDur={safeDur} />
      <OverviewViewportWindow leftPct={viewportLeftPct} widthPct={viewportWidthPct} />
      <div
        className="pointer-events-none absolute inset-y-0 w-0.5 -translate-x-1/2 bg-ink-1"
        style={{ left: `${playheadPct}%` }}
        aria-hidden="true"
      >
        <span className="absolute top-0 left-1/2 h-1 w-1.5 -translate-x-1/2 rounded-full bg-ink-1" />
      </div>
    </div>
  );
});
