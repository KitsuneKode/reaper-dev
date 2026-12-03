import { Crosshair, FastForward, Maximize2, Minus, Plus, Rewind } from "lucide-react";
import { type WheelEvent, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { DitherPrepOverlay } from "../../components/DitherPrepOverlay";
import { useFitBox } from "../../hooks/useFitBox";
import type { MediaPrepProgress } from "../../lib/bridge";
import type { VideoMask, ZoomKeyframe } from "../../lib/types";
import type { OutputGeometry } from "../composite";
import { MaskOverlay } from "./MaskOverlay";
import { SafeAreaOverlay, type SafeAreaPlatform } from "./SafeAreaOverlay";
import { aimViewportStyle } from "./timeline";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";
import { useStagePointer } from "./useStagePointer";

interface VideoStageProps {
  player: VideoPlayer;
  edits: VideoEdits;
  geo: OutputGeometry;
  aimZoom: ZoomKeyframe | null;
  prep?: MediaPrepProgress | null;
  masks?: VideoMask[];
  playheadMs?: number;
  selectedMaskId?: string | null;
  onSelectMask?: (id: string | null) => void;
  onChangeMask?: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask?: (id: string) => void;
  safeArea?: SafeAreaPlatform;
}

const MIN_VIEW_ZOOM = 1;
const MAX_VIEW_ZOOM = 3;
const clampViewZoom = (v: number) =>
  Math.round(Math.max(MIN_VIEW_ZOOM, Math.min(MAX_VIEW_ZOOM, v)) * 100) / 100;

function stageInset(el: HTMLElement, width: number): number {
  if (document.fullscreenElement === el) return 0;
  return width < 520 ? 16 : 28;
}

function StageZoomBar({
  viewZoom,
  onChange,
  onFullscreen,
}: {
  viewZoom: number;
  onChange: (delta: number) => void;
  onFullscreen: () => void;
}) {
  return (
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
        onClick={() => onChange(-0.25)}
      >
        <Minus className="size-3" strokeWidth={2} />
      </Button>
      <Button
        variant="ghost"
        size="xs"
        aria-label="Reset preview zoom"
        onClick={() => onChange(viewZoom === 1 ? 0.5 : 1 - viewZoom)}
      >
        <span className="tnum">{viewZoom === 1 ? "Fit" : `${Math.round(viewZoom * 100)}%`}</span>
      </Button>
      <Button
        variant="ghost"
        size="icon-xs"
        aria-label="Zoom in preview"
        disabled={viewZoom >= MAX_VIEW_ZOOM}
        onClick={() => onChange(0.25)}
      >
        <Plus className="size-3" strokeWidth={2} />
      </Button>
      <Button variant="ghost" size="icon-xs" aria-label="Fullscreen preview" onClick={onFullscreen}>
        <Maximize2 className="size-3" strokeWidth={2} />
      </Button>
    </div>
  );
}

function StageOsdOverlays({
  shuttleDir,
  shuttleRate,
  badge,
  aimActive,
  showSpinner,
}: {
  shuttleDir: number;
  shuttleRate: number;
  badge: string | null;
  aimActive: boolean;
  showSpinner: boolean;
}) {
  return (
    <>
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
      {aimActive && (
        <div className="osd" style={{ top: "auto", bottom: 14, transform: "translateX(-50%)" }}>
          <Crosshair className="h-3.5 w-3.5" strokeWidth={2} />
          Click where the zoom should land
        </div>
      )}
      {showSpinner && (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center text-white">
          <Spinner className="size-6" />
        </div>
      )}
    </>
  );
}

export function VideoStage({
  player,
  edits,
  geo,
  aimZoom,
  prep,
  masks,
  playheadMs = 0,
  selectedMaskId = null,
  onSelectMask,
  onChangeMask,
  onDeleteMask,
  safeArea = "off",
}: VideoStageProps) {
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

  const adjustZoom = (delta: number) => setViewZoom((z) => clampViewZoom(z + delta));

  const onWheel = (e: WheelEvent<HTMLDivElement>) => {
    if (!e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    adjustZoom(e.deltaY < 0 ? 0.25 : -0.25);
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
        {masks && masks.length > 0 && onSelectMask && onChangeMask && onDeleteMask && (
          <MaskOverlay
            masks={masks}
            playheadMs={playheadMs}
            selectedMaskId={selectedMaskId}
            frameRect={{ x: geo.frameX, y: geo.frameY, w: geo.frameW, h: geo.frameH }}
            canvasWidth={geo.outW}
            canvasHeight={geo.outH}
            onSelect={onSelectMask}
            onChangeMask={onChangeMask}
            onDeleteMask={onDeleteMask}
          />
        )}
        {safeArea !== "off" && <SafeAreaOverlay platform={safeArea} />}
        {prep && !prep.done && <DitherPrepOverlay progress={prep} variant="stage" />}
      </div>
      <StageZoomBar
        viewZoom={viewZoom}
        onChange={adjustZoom}
        onFullscreen={player.toggleFullscreen}
      />
      <StageOsdOverlays
        shuttleDir={shuttleDir}
        shuttleRate={shuttleRate}
        badge={badge}
        aimActive={Boolean(aim)}
        showSpinner={player.showSpinner && !prep}
      />
    </div>
  );
}
