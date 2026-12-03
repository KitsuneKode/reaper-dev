import type { PointerEvent, ReactElement } from "react";
import type { AnnotationItem } from "../../lib/types";
import {
  arrowGeometry,
  ellipseOf,
  FONT_STACK,
  inkOn,
  penPathData,
  rectOf,
  stepRadius,
  strokeOf,
  textBox,
  textFont,
} from "../annotations";
import { selectionRect, spotlightPath } from "./geometry";

interface ShapeProps {
  a: AnnotationItem;
  W: number;
  H: number;
  u: number;
  isDraft: boolean;
  cursor: string;
  onPointerDown: (e: PointerEvent<SVGElement>) => void;
  onEditText: (a: AnnotationItem) => void;
}

function ArrowShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const g = arrowGeometry(a, W, H, u);
  return (
    <g onPointerDown={onPointerDown} style={{ cursor }}>
      <line
        x1={g.x1}
        y1={g.y1}
        x2={g.shaftEndX}
        y2={g.shaftEndY}
        stroke="transparent"
        strokeWidth={Math.max(g.sw * 4, 18 * u)}
        strokeLinecap="round"
      />
      <line
        x1={g.x1}
        y1={g.y1}
        x2={g.shaftEndX}
        y2={g.shaftEndY}
        stroke={a.color}
        strokeWidth={g.sw}
        strokeLinecap="round"
      />
      <polygon
        points={g.head.map((pt) => pt.join(",")).join(" ")}
        fill={a.color}
        stroke={a.color}
        strokeWidth={g.sw * 0.5}
        strokeLinejoin="round"
      />
    </g>
  );
}

function BoxShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const r = rectOf(a, W, H);
  const sw = strokeOf(a, u);
  return (
    <g onPointerDown={onPointerDown} style={{ cursor }}>
      <rect
        x={r.x}
        y={r.y}
        width={r.w}
        height={r.h}
        rx={8 * u}
        fill="none"
        stroke="transparent"
        strokeWidth={Math.max(sw * 4, 16 * u)}
      />
      <rect
        x={r.x}
        y={r.y}
        width={r.w}
        height={r.h}
        rx={8 * u}
        fill="none"
        stroke={a.color}
        strokeWidth={sw}
      />
    </g>
  );
}

function EllipseShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const e = ellipseOf(a, W, H);
  const sw = strokeOf(a, u);
  return (
    <g onPointerDown={onPointerDown} style={{ cursor }}>
      <ellipse
        cx={e.cx}
        cy={e.cy}
        rx={e.rx}
        ry={e.ry}
        fill="none"
        stroke="transparent"
        strokeWidth={Math.max(sw * 4, 16 * u)}
      />
      <ellipse
        cx={e.cx}
        cy={e.cy}
        rx={e.rx}
        ry={e.ry}
        fill="none"
        stroke={a.color}
        strokeWidth={sw}
      />
    </g>
  );
}

function PenShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  if (!a.points?.length) return null;
  const d = penPathData(a.points, W, H);
  const sw = strokeOf(a, u);
  return (
    <g
      onPointerDown={onPointerDown}
      style={{ cursor }}
      fill="none"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={d} stroke="transparent" strokeWidth={Math.max(sw * 4, 18 * u)} />
      <path d={d} stroke={a.color} strokeWidth={sw} />
    </g>
  );
}

function HighlightShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const r = rectOf(a, W, H);
  return (
    <rect
      onPointerDown={onPointerDown}
      style={{ cursor }}
      x={r.x}
      y={r.y}
      width={r.w}
      height={r.h}
      rx={4 * u}
      fill={a.color}
      fillOpacity={0.32}
    />
  );
}

function RedactShape({ a, W, H, u, isDraft, cursor, onPointerDown }: ShapeProps) {
  const r = rectOf(a, W, H);
  return (
    <rect
      onPointerDown={onPointerDown}
      style={{ cursor }}
      x={r.x}
      y={r.y}
      width={r.w}
      height={r.h}
      rx={6 * u}
      fill={isDraft ? "rgba(127,127,127,0.25)" : "transparent"}
      stroke={isDraft ? "rgba(255,255,255,0.9)" : "none"}
      strokeDasharray={`${6 * u} ${4 * u}`}
      strokeWidth={1.5 * u}
    />
  );
}

function StepShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  return (
    <g onPointerDown={onPointerDown} style={{ cursor }}>
      <circle
        cx={a.x1 * W}
        cy={a.y1 * H}
        r={stepRadius(u)}
        fill={a.color}
        stroke="var(--annot-halo)"
        strokeWidth={2.5 * u}
      />
      <text
        x={a.x1 * W}
        y={a.y1 * H + u}
        textAnchor="middle"
        dominantBaseline="central"
        fill={inkOn(a.color)}
        style={{
          font: `700 ${Math.round(17 * u)}px ${FONT_STACK}`,
          pointerEvents: "none",
        }}
      >
        {a.step_number ?? 1}
      </text>
    </g>
  );
}

function TextShape({ a, W, H, u, cursor, onPointerDown, onEditText }: ShapeProps) {
  if (!a.text) return null;
  const b = textBox(a, W, H, u);
  return (
    <g
      onPointerDown={onPointerDown}
      style={{ cursor }}
      onDoubleClick={(e) => {
        e.stopPropagation();
        onEditText(a);
      }}
    >
      <rect x={b.x} y={b.y} width={b.w} height={b.h} rx={b.r} fill={a.color} />
      <text
        x={b.x + b.padX}
        y={b.y + b.h / 2 + u}
        dominantBaseline="central"
        fill={inkOn(a.color)}
        style={{ font: textFont(u), pointerEvents: "none" }}
      >
        {a.text}
      </text>
    </g>
  );
}

function SpotlightShape({ a, W, H, u, cursor, onPointerDown }: ShapeProps) {
  const r = rectOf(a, W, H);
  const rad = 10 * u;
  return (
    <g onPointerDown={onPointerDown} style={{ cursor }}>
      <path d={spotlightPath(r, W, H, rad)} fill="var(--annot-spot)" fillRule="evenodd" />
      <rect
        x={r.x}
        y={r.y}
        width={r.w}
        height={r.h}
        rx={rad}
        fill="none"
        stroke="var(--annot-spot-line)"
        strokeWidth={1.5 * u}
      />
    </g>
  );
}

const SHAPES: Record<AnnotationItem["kind"], (props: ShapeProps) => ReactElement | null> = {
  arrow: ArrowShape,
  rect: BoxShape,
  ellipse: EllipseShape,
  pen: PenShape,
  highlight: HighlightShape,
  blur: RedactShape,
  step: StepShape,
  text: TextShape,
  spotlight: SpotlightShape,
};

export function AnnotationShape(props: ShapeProps) {
  const Shape = SHAPES[props.a.kind];
  return <Shape {...props} />;
}

export type ResizeHandle = "nw" | "ne" | "sw" | "se" | "start" | "end";

const BOX_RESIZABLE = new Set<AnnotationItem["kind"]>([
  "rect",
  "ellipse",
  "highlight",
  "blur",
  "spotlight",
]);

export function SelectionOutline({
  a,
  W,
  H,
  u,
  onHandleDown,
}: {
  a: AnnotationItem;
  W: number;
  H: number;
  u: number;
  onHandleDown?: (handle: ResizeHandle) => (e: PointerEvent<SVGElement>) => void;
}) {
  const r = selectionRect(a, W, H, u);
  const pad = 6 * u;
  const hr = Math.max(5.5 * u, 4);
  const handles: { id: ResizeHandle; x: number; y: number; cursor: string }[] = [];
  if (onHandleDown) {
    if (a.kind === "arrow") {
      handles.push(
        { id: "start", x: a.x1 * W, y: a.y1 * H, cursor: "grab" },
        { id: "end", x: a.x2 * W, y: a.y2 * H, cursor: "grab" },
      );
    } else if (BOX_RESIZABLE.has(a.kind)) {
      const box = rectOf(a, W, H);
      handles.push(
        { id: "nw", x: box.x, y: box.y, cursor: "nwse-resize" },
        { id: "ne", x: box.x + box.w, y: box.y, cursor: "nesw-resize" },
        { id: "sw", x: box.x, y: box.y + box.h, cursor: "nesw-resize" },
        { id: "se", x: box.x + box.w, y: box.y + box.h, cursor: "nwse-resize" },
      );
    }
  }
  return (
    <g>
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
      {handles.map((h) => (
        <circle
          key={h.id}
          cx={h.x}
          cy={h.y}
          r={hr}
          fill="var(--annot-halo)"
          stroke="var(--accent)"
          strokeWidth={2 * u}
          style={{ cursor: h.cursor }}
          onPointerDown={onHandleDown?.(h.id)}
        />
      ))}
    </g>
  );
}
