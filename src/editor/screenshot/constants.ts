import {
  Circle,
  EyeOff,
  Focus,
  Hash,
  Highlighter,
  MousePointer2,
  MoveUpRight,
  Pen,
  Square,
  Type,
} from "lucide-react";
import type { AnnotationTool, TextFace } from "../../lib/types";
import type { RedactStyle } from "../annotations";
import { MARK_SPEC } from "../markSpec";

export const TOOLS: {
  id: AnnotationTool;
  label: string;
  key: string;
  Icon: typeof MousePointer2;
}[] = [
  { id: "select", label: "Select", key: "V", Icon: MousePointer2 },
  { id: "arrow", label: "Arrow", key: "A", Icon: MoveUpRight },
  { id: "rect", label: "Rectangle", key: "R", Icon: Square },
  { id: "ellipse", label: "Ellipse", key: "O", Icon: Circle },
  { id: "pen", label: "Pen", key: "P", Icon: Pen },
  { id: "highlight", label: "Highlight", key: "H", Icon: Highlighter },
  { id: "spotlight", label: "Spotlight", key: "L", Icon: Focus },
  { id: "blur", label: "Redact", key: "B", Icon: EyeOff },
  { id: "text", label: "Text", key: "T", Icon: Type },
  { id: "step", label: "Step", key: "N", Icon: Hash },
];

export const COLORS = MARK_SPEC.colors;

export const DEFAULT_COLOR: string = MARK_SPEC.colors[0].value;

export const STROKES = [
  { value: MARK_SPEC.strokeWidths.thin, label: "Thin" },
  { value: MARK_SPEC.strokeWidths.regular, label: "Regular" },
  { value: MARK_SPEC.strokeWidths.bold, label: "Bold" },
];

export const TEXT_FACES = (Object.keys(MARK_SPEC.text.faces) as TextFace[]).map((value) => ({
  value,
  label: MARK_SPEC.text.faces[value].label,
}));

export const REDACT_OPTIONS: { value: RedactStyle; label: string }[] = [
  { value: "pixelate", label: "Pixelate" },
  { value: "blur", label: "Blur" },
  { value: "solid", label: "Solid" },
];

export const SHOT_SHORTCUTS: [string, string[]][] = [
  ["Tools", TOOLS.map((t) => t.key)],
  ["Snap 45° / square", ["Shift"]],
  ["Nudge mark", ["←", "→", "↑", "↓"]],
  ["Duplicate mark", ["Ctrl", "D"]],
  ["Delete mark", ["⌫"]],
  ["Undo", ["Ctrl", "Z"]],
  ["Copy & close", ["Enter"]],
  ["Deselect", ["Esc"]],
];

export const newAnnotationId = () =>
  `ann-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`;

export function toolForKey(key: string): AnnotationTool | null {
  const upper = key.toUpperCase();
  return TOOLS.find((t) => t.key === upper)?.id ?? null;
}
