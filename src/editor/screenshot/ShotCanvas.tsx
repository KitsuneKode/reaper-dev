import { type KeyboardEvent, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useFitBox } from "../../hooks/useFitBox";
import type { AnnotationItem, AnnotationTool, ScreenshotProject } from "../../lib/types";
import { frameRadius, inkOn, needsRedactionCells, type RedactionCells } from "../annotations";
import { onBackdropImageReady } from "../composite";
import { ShotPainter, shotFontsReady, type ShotSource } from "../shotRender";
import { AnnotationShape, DraftOutline, SelectionOutline } from "./AnnotationShape";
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
  source: ShotSource | null;
  cells: RedactionCells | null;
  dims: ShotDims;
  tool: AnnotationTool;
  color: string;
  selected: AnnotationItem | null;
  drawing: ShotDrawing;
}

const CURSORS: Partial<Record<AnnotationTool, string>> = { select: "default", text: "text" };
const PREVIEW_MAX_DPR = 2.5;
const FONT_WAIT_MS = 400;

/** Redactions are painted under every mark, so they sit under them for the pointer too. */
function paintOrder(annotations: readonly AnnotationItem[]): AnnotationItem[] {
  return [
    ...annotations.filter((a) => a.kind === "blur"),
    ...annotations.filter((a) => a.kind !== "blur"),
  ];
}

function shotInset(_el: HTMLElement, width: number): number {
  return width < 520 ? 16 : 48;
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

/** Whether the marks' faces can draw; `epoch` bumps once if they arrive after we gave up waiting. */
function useMarkFonts() {
  const [state, setState] = useState({ ready: false, epoch: 0 });
  useEffect(() => {
    let alive = true;
    const giveUp = window.setTimeout(() => {
      if (alive) setState((s) => (s.ready ? s : { ready: true, epoch: s.epoch }));
    }, FONT_WAIT_MS);
    void shotFontsReady(5000).then(() => {
      if (!alive) return;
      window.clearTimeout(giveUp);
      setState((s) => ({ ready: true, epoch: s.ready ? s.epoch + 1 : s.epoch }));
    });
    return () => {
      alive = false;
      window.clearTimeout(giveUp);
    };
  }, []);
  return state;
}

function useBackdropEpoch(kind: ScreenshotProject["backdrop"]["kind"]) {
  const [epoch, setEpoch] = useState(0);
  useEffect(() => {
    if (kind !== "image") return;
    return onBackdropImageReady(() => setEpoch((e) => e + 1));
  }, [kind]);
  return epoch;
}

export function ShotCanvas({
  project,
  source,
  cells,
  dims,
  tool,
  color,
  selected,
  drawing,
}: ShotCanvasProps) {
  const { W, H, pad, outW, outH, u } = dims;
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const painterRef = useRef<ShotPainter | null>(null);
  const box = useFitBox(stageRef, outW, outH, shotInset);
  const fonts = useMarkFonts();
  const backdropEpoch = useBackdropEpoch(project.backdrop.kind);
  const [painted, setPainted] = useState(false);
  const radius = frameRadius(project, W, H);
  const clipId = `shot-clip-${project.id.replace(/[^\w-]/g, "")}`;
  const itemCursor = tool === "select" ? "move" : "crosshair";
  const editingId = drawing.textEdit?.id ?? null;
  const editingColor = project.annotations.find((a) => a.id === editingId)?.color ?? color;
  const draft = drawing.draft;
  const ready =
    box.w > 0 &&
    fonts.ready &&
    source !== null &&
    (cells !== null || !needsRedactionCells(project.annotations));

  useLayoutEffect(() => {
    const c = canvasRef.current;
    if (!c || !ready) return;
    const dpr = Math.min(PREVIEW_MAX_DPR, window.devicePixelRatio || 1);
    painterRef.current ??= new ShotPainter();
    painterRef.current.paint(c, {
      project,
      source,
      cells,
      width: Math.min(outW, Math.round(box.w * dpr)),
      draft,
      hiddenId: editingId,
      epoch: fonts.epoch * 1000 + backdropEpoch,
    });
    performance.mark("reaper:shot-paint");
    setPainted(true);
  }, [ready, project, source, cells, box.w, outW, draft, editingId, fonts.epoch, backdropEpoch]);

  return (
    <div
      ref={stageRef}
      className="card stage relative flex h-59 shrink-0 items-center justify-center overflow-hidden sm:h-78 lg:h-auto lg:min-w-0 lg:flex-1"
    >
      <div className="relative" style={{ width: box.w, height: box.h }}>
        <canvas
          ref={canvasRef}
          className="shot-preview block h-full w-full"
          data-painted={painted ? "" : undefined}
        />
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
            {paintOrder(project.annotations)
              .filter((a) => a.id !== editingId)
              .map((a) => (
                <AnnotationShape
                  key={a.id}
                  a={a}
                  project={project}
                  W={W}
                  H={H}
                  u={u}
                  cursor={itemCursor}
                  onPointerDown={drawing.onItemDown(a)}
                  onEditText={drawing.editText}
                />
              ))}
            {draft?.kind === "blur" && (
              <DraftOutline a={draft} project={project} W={W} H={H} u={u} />
            )}
            {selected && <SelectionOutline a={selected} project={project} W={W} H={H} u={u} />}
          </g>
        </svg>
        <TextEditor drawing={drawing} dims={dims} color={editingColor} />
      </div>
    </div>
  );
}
