import { Crosshair, FastForward, Maximize2, Minus, Plus, Rewind } from "lucide-react";
import { type WheelEvent, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { useFitBox } from "../../hooks/useFitBox";
import type { ZoomKeyframe } from "../../lib/types";
import type { OutputGeometry } from "../composite";
import { aimViewportStyle } from "./timeline";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";
import { useStagePointer } from "./useStagePointer";

interface VideoStageProps {
  player: VideoPlayer;
  edits: VideoEdits;
  geo: OutputGeometry;
  aimZoom: ZoomKeyframe | null;
}

const MIN_VIEW_ZOOM = 1;
const MAX_VIEW_ZOOM = 3;
const clampViewZoom = (v: number) =>
  Math.round(Math.max(MIN_VIEW_ZOOM, Math.min(MAX_VIEW_ZOOM, v)) * 100) / 100;

function stageInset(el: HTMLElement, width: number): number {
  if (document.fullscreenElement === el) return 0;
  return width < 520 ? 16 : 28;
}

export function VideoStage({ player, edits, geo, aimZoom }: VideoStageProps) {
  const { stageRef, canvasRef, playheadRef, renderAt } = player;
  const [viewZoom, setViewZoom] = useState(1);
  const box = useFitBox(stageRef, geo.outW, geo.outH, stageInset);
  const pointer = useStagePointer(player, edits);
  const aim = aimZoom ? aimViewportStyle(aimZoom, geo) : null;
  const badge = player.holdFast ? "2×" : player.osd;
  const { dir: shuttleDir, rate: shuttleRate } = player.shuttleState;
  const displayW = Math.round(box.w * viewZoom);
  const displayH = Math.round(box.h * viewZoom);

  useEffect(() => {
    const c = canvasRef.current;
    if (!c || box.w === 0) return;
    const dpr = Math.min(2.5, Math.max(1.5, window.devicePixelRatio || 1));
    c.width = Math.min(geo.outW, Math.round(box.w * dpr));
    c.height = Math.round((c.width * geo.outH) / geo.outW);
    renderAt(playheadRef.current);
  }, [box.w, geo.outW, geo.outH, renderAt, canvasRef, playheadRef]);

  const onWheel = (e: WheelEvent<HTMLDivElement>) => {
    if (!e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    setViewZoom((z) => clampViewZoom(z + (e.deltaY < 0 ? 0.25 : -0.25)));
  };

  return (
    <div
      ref={stageRef}
      className={viewZoom > 1 ? "stage ve-stage overflow-auto" : "stage ve-stage"}
      onWheel={onWheel}
    >
      <div className="relative m-auto shrink-0" style={{ width: displayW, height: displayH }}>
        <canvas
          ref={canvasRef}
          aria-label="Preview. Space plays, hold for 2×."
          className="ve-canvas"
          style={{ cursor: aim ? "crosshair" : pointer.hoverCursor, touchAction: "none" }}
          onPointerDown={pointer.onPointerDown}
          onPointerMove={pointer.onPointerMove}
          onPointerUp={pointer.onPointerUp}
          onPointerCancel={pointer.onPointerCancel}
          onLostPointerCapture={pointer.onPointerCancel}
          onDoubleClick={player.toggleFullscreen}
        />
        {aim && <div className="ve-aim" style={aim} />}
      </div>
      <div
        className="absolute right-3 bottom-3 z-10 flex items-center gap-0.5 rounded-lg border border-border/70 bg-background/80 p-0.5 backdrop-blur-md"
        role="group"
        aria-label="Preview zoom"
      >
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Zoom out preview"
          disabled={viewZoom <= MIN_VIEW_ZOOM}
          onClick={() => setViewZoom((z) => clampViewZoom(z - 0.25))}
        >
          <Minus className="size-3" strokeWidth={2} />
        </Button>
        <Button
          variant="ghost"
          size="xs"
          aria-label="Reset preview zoom"
          onClick={() => setViewZoom((z) => (z === 1 ? 1.5 : 1))}
        >
          <span className="tnum">{viewZoom === 1 ? "Fit" : `${Math.round(viewZoom * 100)}%`}</span>
        </Button>
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Zoom in preview"
          disabled={viewZoom >= MAX_VIEW_ZOOM}
          onClick={() => setViewZoom((z) => clampViewZoom(z + 0.25))}
        >
          <Plus className="size-3" strokeWidth={2} />
        </Button>
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Fullscreen preview"
          onClick={player.toggleFullscreen}
        >
          <Maximize2 className="size-3" strokeWidth={2} />
        </Button>
      </div>
      {shuttleDir !== 0 && (
        <div className="osd osd-shuttle" role="status">
          {shuttleDir < 0 ? (
            <Rewind className="size-3.5" strokeWidth={2} aria-hidden="true" />
          ) : (
            <FastForward className="size-3.5" strokeWidth={2} aria-hidden="true" />
          )}
          <span className="sr-only">{shuttleDir < 0 ? "Reverse" : "Forward"}</span>
          <span>{shuttleRate}×</span>
        </div>
      )}
      {badge && (
        <div className="osd" style={{ transform: "translateX(-50%)" }}>
          {badge}
        </div>
      )}
      {aim && (
        <div className="osd" style={{ top: "auto", bottom: 14, transform: "translateX(-50%)" }}>
          <Crosshair className="h-3.5 w-3.5" strokeWidth={2} />
          Click where the zoom should land
        </div>
      )}
      {player.showSpinner && (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center text-white">
          <Spinner className="size-6" />
        </div>
      )}
    </div>
  );
}
