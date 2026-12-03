import type { PointerEvent, ReactElement } from "react";
import type { AnnotationItem, ScreenshotProject } from "../../lib/types";
import {
  arrowGeometry,
  ellipseOf,
  penPathData,
  rectOf,
  redactionInFrame,
  stepRadius,
  strokeOf,
  textBox,
} from "../annotations";
import { selectionRect } from "./geometry";

/**
 * Marks are painted on the canvas by the same code as the export. These shapes are only
 * where the pointer can grab them: transparent, a little wider than the ink.
 */
interface ShapeProps {
  a: AnnotationItem;
  project: Pick<ScreenshotProject, "crop">;
  W: number;
  H: number;
  u: number;
  cursor: string;
  onPointerDown: (e: PointerEvent<SVGElement>) => void;
  onEditText: (a: AnnotationItem) => void;
}

const HIT = "transparent";

function ArrowHit({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const g = arrowGeometry(a, W, H, u);
  return (
    <line
      onPointerDown={onPointerDown}
      style={{ cursor }}
      x1={g.x1}
      y1={g.y1}
      x2={g.x2}
      y2={g.y2}
      stroke={HIT}
      strokeWidth={Math.max(g.sw * 4, 18 * u)}
      strokeLinecap="round"
    />
  );
}

function BoxHit({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const r = rectOf(a, W, H);
  return (
    <rect
      onPointerDown={onPointerDown}
      style={{ cursor }}
      x={r.x}
      y={r.y}
      width={r.w}
      height={r.h}
      fill="none"
      stroke={HIT}
      strokeWidth={Math.max(strokeOf(a, u) * 4, 16 * u)}
    />
  );
}

function EllipseHit({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const e = ellipseOf(a, W, H);
  return (
    <ellipse
      onPointerDown={onPointerDown}
      style={{ cursor }}
      cx={e.cx}
      cy={e.cy}
      rx={e.rx}
      ry={e.ry}
      fill="none"
      stroke={HIT}
      strokeWidth={Math.max(strokeOf(a, u) * 4, 16 * u)}
    />
  );
}

function PenHit({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  if (!a.points?.length) return null;
  return (
    <path
      onPointerDown={onPointerDown}
      style={{ cursor }}
      d={penPathData(a.points, W, H)}
      fill="none"
      stroke={HIT}
      strokeLinecap="round"
      strokeLinejoin="round"
      strokeWidth={Math.max(strokeOf(a, u) * 4, 18 * u)}
    />
  );
}

function AreaHit({ a, W, H, cursor, onPointerDown }: ShapeProps) {
  const r = rectOf(a, W, H);
  return (
    <rect
      onPointerDown={onPointerDown}
      style={{ cursor }}
      x={r.x}
      y={r.y}
      width={r.w}
      height={r.h}
      fill={HIT}
    />
  );
}

function RedactHit(props: ShapeProps) {
  return <AreaHit {...props} a={redactionInFrame(props.project, props.a, props.W, props.H)} />;
}

function StepHit({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  return (
    <circle
      onPointerDown={onPointerDown}
      style={{ cursor }}
      cx={a.x1 * W}
      cy={a.y1 * H}
      r={stepRadius(u)}
      fill={HIT}
    />
  );
}

function TextHit({ a, W, H, u, cursor, onPointerDown, onEditText }: ShapeProps) {
  if (!a.text) return null;
  const b = textBox(a, W, H, u);
  return (
    <rect
      onPointerDown={onPointerDown}
      onDoubleClick={(e) => {
        e.stopPropagation();
        onEditText(a);
      }}
      style={{ cursor }}
      x={b.x}
      y={b.y}
      width={b.w}
      height={b.h}
      rx={b.r}
      fill={HIT}
    />
  );
}

const HITS: Record<AnnotationItem["kind"], (props: ShapeProps) => ReactElement | null> = {
  arrow: ArrowHit,
  rect: BoxHit,
  ellipse: EllipseHit,
  pen: PenHit,
  highlight: AreaHit,
  blur: RedactHit,
  step: StepHit,
  text: TextHit,
  spotlight: BoxHit,
};

export function AnnotationShape(props: ShapeProps) {
  const Hit = HITS[props.a.kind];
  return (
    <g data-mark={props.a.id}>
      <Hit {...props} />
    </g>
  );
}

interface OutlineProps {
  a: AnnotationItem;
  project: Pick<ScreenshotProject, "crop">;
  W: number;
  H: number;
  u: number;
}

function inFrame({ a, project, W, H }: OutlineProps) {
  return a.kind === "blur" ? redactionInFrame(project, a, W, H) : a;
}

/** The bounds of a redaction while it is dragged out; its real pixels are on the canvas. */
export function DraftOutline(props: OutlineProps) {
  const { W, H, u } = props;
  const r = rectOf(inFrame(props), W, H);
  return (
    <rect
      x={r.x}
      y={r.y}
      width={r.w}
      height={r.h}
      rx={6 * u}
      fill="none"
      stroke="var(--annot-halo)"
      strokeDasharray={`${6 * u} ${4 * u}`}
      strokeWidth={1.5 * u}
      style={{ mixBlendMode: "difference", pointerEvents: "none" }}
    />
  );
}

export function SelectionOutline(props: OutlineProps) {
  const { W, H, u } = props;
  const r = selectionRect(inFrame(props), W, H, u);
  const pad = 6 * u;
  return (
    <rect
      x={r.x - pad}
      y={r.y - pad}
      width={r.w + pad * 2}
      height={r.h + pad * 2}
      rx={6 * u}
      fill="none"
      stroke="var(--annot-halo)"
      strokeWidth={1.5 * u}
      strokeDasharray={`${5 * u} ${4 * u}`}
      style={{ mixBlendMode: "difference", pointerEvents: "none" }}
    />
  );
}
