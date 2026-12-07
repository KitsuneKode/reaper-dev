import type { AnnotationItem } from "../../lib/types";
import { rectOf, stepRadius, textBox } from "../annotations";

export const PEN_MIN_STEP = 2;
export const PEN_MAX_POINTS = 4000;

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export function selectionRect(a: AnnotationItem, W: number, H: number, u: number): Rect {
  if (a.kind === "step") {
    const r = stepRadius(a, u);
    return { x: a.x1 * W - r, y: a.y1 * H - r, w: r * 2, h: r * 2 };
  }
  if (a.kind === "text") {
    const b = textBox(a, W, H, u);
    return { x: b.x, y: b.y, w: b.w, h: b.h };
  }
  return rectOf(a, W, H);
}

export function spotlightPath(r: Rect, W: number, H: number, rad: number): string {
  const right = r.x + r.w;
  const bottom = r.y + r.h;
  return [
    `M 0 0 H ${W} V ${H} H 0 Z`,
    `M ${r.x + rad} ${r.y} H ${right - rad} Q ${right} ${r.y} ${right} ${r.y + rad}`,
    `V ${bottom - rad} Q ${right} ${bottom} ${right - rad} ${bottom}`,
    `H ${r.x + rad} Q ${r.x} ${bottom} ${r.x} ${bottom - rad}`,
    `V ${r.y + rad} Q ${r.x} ${r.y} ${r.x + rad} ${r.y} Z`,
  ].join(" ");
}

export function moveAnnotation(a: AnnotationItem, dx: number, dy: number): AnnotationItem {
  const moved = { ...a, x1: a.x1 + dx, y1: a.y1 + dy, x2: a.x2 + dx, y2: a.y2 + dy };
  return a.points
    ? { ...moved, points: a.points.map((p) => ({ x: p.x + dx, y: p.y + dy })) }
    : moved;
}

export function constrainAngle45(
  x1: number,
  y1: number,
  x: number,
  y: number,
  W: number,
  H: number,
): { x: number; y: number } {
  const dx = (x - x1) * W;
  const dy = (y - y1) * H;
  const dist = Math.hypot(dx, dy);
  if (dist < 1e-6) return { x, y };
  const angle = Math.round(Math.atan2(dy, dx) / (Math.PI / 4)) * (Math.PI / 4);
  const nx = x1 + (Math.cos(angle) * dist) / W;
  const ny = y1 + (Math.sin(angle) * dist) / H;
  return { x: Math.max(0, Math.min(1, nx)), y: Math.max(0, Math.min(1, ny)) };
}

export function constrainSquare(
  x1: number,
  y1: number,
  x: number,
  y: number,
  W: number,
  H: number,
): { x: number; y: number } {
  const dx = (x - x1) * W;
  const dy = (y - y1) * H;
  const roomX = (dx < 0 ? x1 : 1 - x1) * W;
  const roomY = (dy < 0 ? y1 : 1 - y1) * H;
  const side = Math.min(Math.max(Math.abs(dx), Math.abs(dy)), roomX, roomY);
  return { x: x1 + (Math.sign(dx) || 1) * (side / W), y: y1 + (Math.sign(dy) || 1) * (side / H) };
}

export function extendPen(
  a: AnnotationItem,
  x: number,
  y: number,
  W: number,
  H: number,
  u: number,
): AnnotationItem {
  const points = a.points ?? [];
  const last = points[points.length - 1];
  if (last && Math.hypot((x - last.x) * W, (y - last.y) * H) < PEN_MIN_STEP * u) return a;
  if (points.length >= PEN_MAX_POINTS) return a;
  return {
    ...a,
    points: [...points, { x, y }],
    x1: Math.min(a.x1, x),
    y1: Math.min(a.y1, y),
    x2: Math.max(a.x2, x),
    y2: Math.max(a.y2, y),
  };
}

export function nextStepNumber(annotations: readonly AnnotationItem[]): number {
  return (
    annotations.reduce(
      (acc, a) => (a.kind === "step" ? Math.max(acc, a.step_number ?? 0) : acc),
      0,
    ) + 1
  );
}

export function isMeaningfulDraft(a: AnnotationItem, W: number, H: number, u: number): boolean {
  return Math.hypot((a.x2 - a.x1) * W, (a.y2 - a.y1) * H) > 8 * u;
}

export function cropOrNull(c: { zoom: number; x: number; y: number }) {
  return c.zoom <= 1.005 && Math.abs(c.x) < 0.005 && Math.abs(c.y) < 0.005 ? null : c;
}

export function keepSelection(id: string | null, annotations: readonly AnnotationItem[]) {
  return id && annotations.some((a) => a.id === id) ? id : null;
}
