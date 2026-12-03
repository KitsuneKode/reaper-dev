import { Minus, Plus } from "lucide-react";
import { type KeyboardEvent, type WheelEvent, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { useFitBox } from "../../hooks/useFitBox";
import type { AnnotationItem, AnnotationTool, ScreenshotProject } from "../../lib/types";
import { inkOn, renderShotComposite } from "../annotations";
import { AnnotationShape, SelectionOutline } from "./AnnotationShape";
import type { ShotDrawing } from "./useShotDrawing";

export interface ShotDims {
  W: number;
  H: number;
  pad: number;
  outW: number;
  outH: number;
  u: number;
}

interface ShotCanvasProps {
  project: ScreenshotProject;
  img: HTMLImageElement | null;
  dims: ShotDims;
  tool: AnnotationTool;
  color: string;
  selected: AnnotationItem | null;
  drawing: ShotDrawing;
}

const CURSORS: Partial<Record<AnnotationTool, string>> = { select: "default", text: "text" };
const MIN_SHOT_ZOOM = 1;
const MAX_SHOT_ZOOM = 3;
const clampShotZoom = (v: number) =>
  Math.round(Math.max(MIN_SHOT_ZOOM, Math.min(MAX_SHOT_ZOOM, v)) * 100) / 100;

function shotInset(_el: HTMLElement, width: number): number {
  return width < 520 ? 14 : 28;
}

function TextEditor({
  drawing,
  dims,
  color,
}: {
  drawing: ShotDrawing;
  dims: ShotDims;
  color: string;
}) {
  const te = drawing.textEdit;
  if (!te) return null;
  const { W, H, pad, outW, outH } = dims;
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") {
      e.preventDefault();
      drawing.commitText();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      drawing.cancelText();
    }
  };
  return (
    <div
      className="absolute z-10"
      style={{
        left: `${((pad + te.x * W) / outW) * 100}%`,
        top: `${((pad + te.y * H) / outH) * 100}%`,
        transform: "translateY(-50%)",
      }}
    >
      <input
        ref={drawing.textInputRef}
        value={te.value}
        onChange={(e) => drawing.setTextEdit({ ...te, value: e.target.value })}
        onKeyDown={onKeyDown}
        onBlur={drawing.commitText}
        placeholder="Label"
        aria-label="Label text"
        maxLength={240}
        className="h-8 min-w-40 max-w-105 rounded-md border-0 px-2.5 text-sm font-semibold outline-none"
        style={{ background: color, color: inkOn(color), boxShadow: "var(--shadow-pop)" }}
      />
    </div>
  );
}

export function ShotCanvas({
  project,
  img,
  dims,
  tool,
  color,
  selected,
  drawing,
}: ShotCanvasProps) {
  const { W, H, pad, outW, outH, u } = dims;
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const [viewZoom, setViewZoom] = useState(1);
  const box = useFitBox(stageRef, outW, outH, shotInset);
  const displayW = Math.round(box.w * viewZoom);
  const displayH = Math.round(box.h * viewZoom);
  const radius = Math.max(0, Math.min(project.frame.radius, W / 2, H / 2));
  const clipId = `shot-clip-${project.id.replace(/[^\w-]/g, "")}`;
  const itemCursor = tool === "select" ? "move" : "crosshair";
  const editingId = drawing.textEdit?.id ?? null;
  const editingColor = project.annotations.find((a) => a.id === editingId)?.color ?? color;

  useEffect(() => {
    const c = canvasRef.current;
    if (!c || displayW === 0) return;
    let alive = true;
    const dpr = Math.min(2.5, window.devicePixelRatio || 1);
    const draw = () => {
      if (!alive) return;
      renderShotComposite(c, project, img, Math.min(outW, Math.round(displayW * dpr)), {
        annotations: "redactions",
      });
    };
    draw();
    if ("fonts" in document) void document.fonts.ready.then(draw);
    return () => {
      alive = false;
    };
  }, [project, img, displayW, outW]);

  const onWheel = (e: WheelEvent<HTMLDivElement>) => {
    if (!e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    setViewZoom((z) => clampShotZoom(z + (e.deltaY < 0 ? 0.25 : -0.25)));
  };

  return (
    <div
      ref={stageRef}
      onWheel={onWheel}
      className={
        viewZoom > 1
          ? "card stage relative flex h-59 shrink-0 overflow-auto sm:h-78 lg:h-auto lg:min-w-0 lg:flex-1"
          : "card stage relative flex h-59 shrink-0 items-center justify-center overflow-hidden sm:h-78 lg:h-auto lg:min-w-0 lg:flex-1"
      }
    >
      <div className="relative m-auto shrink-0" style={{ width: displayW, height: displayH }}>
        <canvas ref={canvasRef} className="block h-full w-full" />
        <svg
          ref={drawing.svgRef}
          viewBox={`0 0 ${W} ${H}`}
          preserveAspectRatio="none"
          className="absolute select-none"
          style={{
            left: `${(pad / outW) * 100}%`,
            top: `${(pad / outH) * 100}%`,
            width: `${(W / outW) * 100}%`,
            height: `${(H / outH) * 100}%`,
            cursor: CURSORS[tool] ?? "crosshair",
            touchAction: "none",
            overflow: "hidden",
          }}
          role="img"
          aria-label={`Screenshot with ${project.annotations.length} marks`}
          onPointerDown={drawing.onStageDown}
          onPointerMove={drawing.onStageMove}
          onPointerUp={drawing.onStageUp}
          onPointerCancel={drawing.onStageCancel}
        >
          <defs>
            <clipPath id={clipId}>
              <rect x={0} y={0} width={W} height={H} rx={radius} />
            </clipPath>
          </defs>
          <rect x={0} y={0} width={W} height={H} fill="transparent" />
          <g clipPath={`url(#${clipId})`}>
            {drawing.visible
              .filter((a) => a.id !== editingId)
              .map((a) => (
                <AnnotationShape
                  key={a.id}
                  a={a}
                  W={W}
                  H={H}
                  u={u}
                  isDraft={drawing.draft?.id === a.id}
                  cursor={itemCursor}
                  onPointerDown={drawing.onItemDown(a)}
                  onEditText={drawing.editText}
                />
              ))}
            {selected && (
              <SelectionOutline
                a={selected}
                W={W}
                H={H}
                u={u}
                onHandleDown={(handle) => drawing.onHandleDown(selected, handle)}
              />
            )}
          </g>
        </svg>
        <TextEditor drawing={drawing} dims={dims} color={editingColor} />
      </div>
      <div
        className="absolute right-3 bottom-3 z-10 flex items-center gap-0.5 rounded-lg border border-border/70 bg-background/80 p-0.5 backdrop-blur-md"
        role="group"
        aria-label="Canvas zoom"
      >
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Zoom out screenshot"
          disabled={viewZoom <= MIN_SHOT_ZOOM}
          onClick={() => setViewZoom((z) => clampShotZoom(z - 0.25))}
        >
          <Minus className="size-3" strokeWidth={2} />
        </Button>
        <Button
          variant="ghost"
          size="xs"
          aria-label="Reset screenshot zoom"
          onClick={() => setViewZoom((z) => (z === 1 ? 1.5 : 1))}
        >
          <span className="tnum">{viewZoom === 1 ? "Fit" : `${Math.round(viewZoom * 100)}%`}</span>
        </Button>
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Zoom in screenshot"
          disabled={viewZoom >= MAX_SHOT_ZOOM}
          onClick={() => setViewZoom((z) => clampShotZoom(z + 0.25))}
        >
          <Plus className="size-3" strokeWidth={2} />
        </Button>
      </div>
    </div>
  );
}
