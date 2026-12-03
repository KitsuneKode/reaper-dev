import { EyeOff, Sparkles, Trash2 } from "lucide-react";
import { type KeyboardEvent, memo, type PointerEvent, useMemo, useRef } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { VideoMask, VideoMaskStyle } from "../../lib/types";
import {
  activeMasksAt,
  type MaskCorner,
  type MaskRect,
  moveMaskRect,
  nextMaskStyle,
  resizeMaskRect,
} from "./timelineOverview";

export interface MaskOverlayProps {
  masks: VideoMask[];
  playheadMs: number;
  selectedMaskId: string | null;
  frameRect: { x: number; y: number; w: number; h: number };
  canvasWidth: number;
  canvasHeight: number;
  onSelect: (id: string | null) => void;
  onChangeMask: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask: (id: string) => void;
}

interface MaskDragState {
  pointerId: number;
  maskId: string;
  mode: "move" | MaskCorner;
  downX: number;
  downY: number;
  orig: MaskRect;
  frameCssW: number;
  frameCssH: number;
}

const STYLE_LABELS: Record<VideoMaskStyle, string> = {
  blur: "Blur",
  pixelate: "Pixelate",
  solid: "Solid",
};

const HANDLE_SPECS: readonly { corner: MaskCorner; label: string; className: string }[] = [
  { corner: "nw", label: "Resize top-left", className: "-top-1.5 -left-1.5 cursor-nwse-resize" },
  { corner: "ne", label: "Resize top-right", className: "-top-1.5 -right-1.5 cursor-nesw-resize" },
  {
    corner: "sw",
    label: "Resize bottom-left",
    className: "-bottom-1.5 -left-1.5 cursor-nesw-resize",
  },
  {
    corner: "se",
    label: "Resize bottom-right",
    className: "-bottom-1.5 -right-1.5 cursor-nwse-resize",
  },
];

function MaskMicroToolbar({
  mask,
  placeBelow,
  onChangeMask,
  onDeleteMask,
}: {
  mask: VideoMask;
  placeBelow: boolean;
  onChangeMask: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask: (id: string) => void;
}) {
  const isHighlight = mask.kind === "highlight";

  return (
    <div
      role="toolbar"
      aria-label="Mask actions"
      className={cn(
        "pointer-events-auto absolute left-1/2 z-20 flex -translate-x-1/2 items-center gap-0.5 rounded-lg border border-line-strong bg-popover/95 p-0.5 shadow-pop backdrop-blur-md",
        placeBelow ? "top-full mt-1.5" : "bottom-full mb-1.5",
      )}
      onPointerDown={(e) => e.stopPropagation()}
    >
      <Button
        variant="ghost"
        size="xs"
        aria-label={isHighlight ? "Switch to privacy mask" : "Switch to spotlight"}
        onClick={() =>
          onChangeMask(mask.id, {
            kind: isHighlight ? "mask" : "highlight",
            opacity: isHighlight ? 1 : 0.65,
          })
        }
      >
        {isHighlight ? (
          <Sparkles data-icon="inline-start" strokeWidth={1.75} />
        ) : (
          <EyeOff data-icon="inline-start" strokeWidth={1.75} />
        )}
        {isHighlight ? "Spotlight" : "Mask"}
      </Button>
      <Button
        variant="ghost"
        size="xs"
        aria-label={`Style: ${STYLE_LABELS[mask.style]}. Click to cycle.`}
        onClick={() => onChangeMask(mask.id, { style: nextMaskStyle(mask.style) })}
      >
        {STYLE_LABELS[mask.style]}
      </Button>
      <Button
        variant="destructive"
        size="icon-xs"
        aria-label="Delete mask"
        onClick={() => onDeleteMask(mask.id)}
      >
        <Trash2 strokeWidth={1.75} />
      </Button>
    </div>
  );
}

function MaskCornerHandles({
  mask,
  onStartResize,
}: {
  mask: VideoMask;
  onStartResize: (e: PointerEvent<HTMLButtonElement>, mask: VideoMask, corner: MaskCorner) => void;
}) {
  return (
    <>
      {HANDLE_SPECS.map((h) => (
        <button
          key={h.corner}
          type="button"
          aria-label={h.label}
          className={cn(
            "pointer-events-auto absolute z-10 size-2.5 rounded-sm border border-primary bg-background transition-transform hover:scale-125 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
            h.className,
          )}
          style={{ touchAction: "none" }}
          onPointerDown={(e) => onStartResize(e, mask, h.corner)}
        />
      ))}
    </>
  );
}

function MaskItemBox({
  mask,
  selected,
  style,
  onStartMove,
  onStartResize,
  onKeyDown,
  onChangeMask,
  onDeleteMask,
}: {
  mask: VideoMask;
  selected: boolean;
  style: { left: string; top: string; width: string; height: string };
  onStartMove: (e: PointerEvent<HTMLButtonElement>, mask: VideoMask) => void;
  onStartResize: (e: PointerEvent<HTMLButtonElement>, mask: VideoMask, corner: MaskCorner) => void;
  onKeyDown: (e: KeyboardEvent<HTMLButtonElement>, mask: VideoMask) => void;
  onChangeMask: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask: (id: string) => void;
}) {
  const isHighlight = mask.kind === "highlight";

  return (
    <div className="pointer-events-none absolute" style={style}>
      <button
        type="button"
        aria-label={isHighlight ? "Spotlight region. Drag to move." : "Privacy mask. Drag to move."}
        aria-pressed={selected}
        className={cn(
          "pointer-events-auto absolute inset-0 cursor-grab rounded-sm border transition-colors active:cursor-grabbing focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
          selected
            ? isHighlight
              ? "border-primary bg-primary-soft/40"
              : "border-danger bg-danger-soft/45"
            : "border-ink-1/45 border-dashed bg-scrim/15 hover:border-ink-1/80",
        )}
        style={{ touchAction: "none" }}
        onPointerDown={(e) => onStartMove(e, mask)}
        onKeyDown={(e) => onKeyDown(e, mask)}
      />
      {selected && (
        <>
          <MaskCornerHandles mask={mask} onStartResize={onStartResize} />
          <MaskMicroToolbar
            mask={mask}
            placeBelow={mask.y < 0.16}
            onChangeMask={onChangeMask}
            onDeleteMask={onDeleteMask}
          />
        </>
      )}
    </div>
  );
}

export const MaskOverlay = memo(function MaskOverlay({
  masks,
  playheadMs,
  selectedMaskId,
  frameRect,
  canvasWidth,
  canvasHeight,
  onSelect,
  onChangeMask,
  onDeleteMask,
}: MaskOverlayProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const dragRef = useRef<MaskDragState | null>(null);

  const active = useMemo(() => activeMasksAt(masks, playheadMs), [masks, playheadMs]);

  if (
    active.length === 0 ||
    canvasWidth <= 0 ||
    canvasHeight <= 0 ||
    frameRect.w <= 0 ||
    frameRect.h <= 0
  ) {
    return null;
  }

  const measureFrameCss = () => {
    const rect = containerRef.current?.getBoundingClientRect();
    const overlayW = Math.max(1, rect?.width ?? canvasWidth);
    const overlayH = Math.max(1, rect?.height ?? canvasHeight);
    return {
      frameCssW: Math.max(1, overlayW * (frameRect.w / canvasWidth)),
      frameCssH: Math.max(1, overlayH * (frameRect.h / canvasHeight)),
    };
  };

  const beginDrag = (e: PointerEvent<HTMLElement>, mask: VideoMask, mode: "move" | MaskCorner) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.currentTarget.setPointerCapture(e.pointerId);
    onSelect(mask.id);
    const { frameCssW, frameCssH } = measureFrameCss();
    dragRef.current = {
      pointerId: e.pointerId,
      maskId: mask.id,
      mode,
      downX: e.clientX,
      downY: e.clientY,
      orig: { x: mask.x, y: mask.y, w: mask.w, h: mask.h },
      frameCssW,
      frameCssH,
    };
  };

  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (drag?.pointerId !== e.pointerId) return;
    e.stopPropagation();
    const dx = (e.clientX - drag.downX) / drag.frameCssW;
    const dy = (e.clientY - drag.downY) / drag.frameCssH;
    const next =
      drag.mode === "move"
        ? moveMaskRect(drag.orig, dx, dy)
        : resizeMaskRect(drag.orig, drag.mode, dx, dy);
    onChangeMask(drag.maskId, next);
  };

  const endDrag = (e: PointerEvent<HTMLDivElement>) => {
    if (dragRef.current?.pointerId === e.pointerId) {
      e.stopPropagation();
      dragRef.current = null;
    }
  };

  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>, mask: VideoMask) => {
    if (e.key === "Escape") {
      e.preventDefault();
      onSelect(null);
      return;
    }
    if (e.key === "Delete" || e.key === "Backspace") {
      e.preventDefault();
      onDeleteMask(mask.id);
      return;
    }
    const step = e.shiftKey ? 0.05 : 0.01;
    const deltas: Record<string, [number, number]> = {
      ArrowLeft: [-step, 0],
      ArrowRight: [step, 0],
      ArrowUp: [0, -step],
      ArrowDown: [0, step],
    };
    const delta = deltas[e.key];
    if (!delta) return;
    e.preventDefault();
    onChangeMask(mask.id, moveMaskRect(mask, delta[0], delta[1]));
  };

  return (
    <div
      ref={containerRef}
      className="pointer-events-none absolute inset-0 z-10 overflow-visible"
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onLostPointerCapture={endDrag}
    >
      {active.map((mask) => (
        <MaskItemBox
          key={mask.id}
          mask={mask}
          selected={mask.id === selectedMaskId}
          style={{
            left: `${((frameRect.x + mask.x * frameRect.w) / canvasWidth) * 100}%`,
            top: `${((frameRect.y + mask.y * frameRect.h) / canvasHeight) * 100}%`,
            width: `${((mask.w * frameRect.w) / canvasWidth) * 100}%`,
            height: `${((mask.h * frameRect.h) / canvasHeight) * 100}%`,
          }}
          onStartMove={(e, item) => beginDrag(e, item, "move")}
          onStartResize={(e, item, corner) => beginDrag(e, item, corner)}
          onKeyDown={onKeyDown}
          onChangeMask={onChangeMask}
          onDeleteMask={onDeleteMask}
        />
      ))}
    </div>
  );
});
