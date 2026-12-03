import {
  type PointerEvent as ReactPointerEvent,
  type RefObject,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { AnnotationItem, AnnotationTool, ScreenshotProject } from "../../lib/types";
import type { RedactStyle } from "../annotations";
import type { ResizeHandle } from "./AnnotationShape";
import { newAnnotationId } from "./constants";
import {
  constrainSquare,
  extendPen,
  isMeaningfulDraft,
  moveAnnotation,
  nextStepNumber,
} from "./geometry";
import type { ShotHistory } from "./useShotHistory";

export interface TextEdit {
  id: string | null;
  x: number;
  y: number;
  value: string;
}

interface DragSession {
  id: number;
  itemId: string;
  startX: number;
  startY: number;
  orig: AnnotationItem;
  pushed: boolean;
  handle?: ResizeHandle;
}

interface DrawingDeps {
  tool: AnnotationTool;
  color: string;
  strokeWidth: number;
  redactStyle: RedactStyle;
  W: number;
  H: number;
  u: number;
  annotations: AnnotationItem[];
  projectRef: RefObject<ScreenshotProject>;
  history: ShotHistory;
  setSelectedId: (id: string | null) => void;
}

type SvgPointer = ReactPointerEvent<SVGSVGElement>;

function draftExtras(
  tool: AnnotationTool,
  p: { x: number; y: number },
  redactStyle: RedactStyle,
): Partial<AnnotationItem> {
  if (tool === "pen") return { points: [p] };
  if (tool === "blur") return { redact_style: redactStyle, text: redactStyle };
  return {};
}

function growDraft(
  draft: AnnotationItem,
  p: { x: number; y: number },
  square: boolean,
  W: number,
  H: number,
  u: number,
): AnnotationItem {
  if (draft.kind === "pen") return extendPen(draft, p.x, p.y, W, H, u);
  const end =
    square && (draft.kind === "rect" || draft.kind === "ellipse")
      ? constrainSquare(draft.x1, draft.y1, p.x, p.y, W, H)
      : p;
  return { ...draft, x2: end.x, y2: end.y };
}

export function useShotDrawing({
  tool,
  color,
  strokeWidth,
  redactStyle,
  W,
  H,
  u,
  annotations,
  projectRef,
  history,
  setSelectedId,
}: DrawingDeps) {
  const [draft, setDraftState] = useState<AnnotationItem | null>(null);
  const [textEdit, setTextEditState] = useState<TextEdit | null>(null);
  const draftRef = useRef<AnnotationItem | null>(null);
  const textEditRef = useRef<TextEdit | null>(null);
  const drawPointerRef = useRef<number | null>(null);
  const dragRef = useRef<DragSession | null>(null);
  const svgRef = useRef<SVGSVGElement>(null);
  const textInputRef = useRef<HTMLInputElement>(null);
  const { commit, checkpoint } = history;

  const setDraft = useCallback((next: AnnotationItem | null) => {
    draftRef.current = next;
    setDraftState(next);
  }, []);

  const setTextEdit = useCallback((next: TextEdit | null) => {
    textEditRef.current = next;
    setTextEditState(next);
  }, []);

  const toNorm = (clientX: number, clientY: number) => {
    const svg = svgRef.current;
    if (!svg) return { x: 0.5, y: 0.5 };
    const r = svg.getBoundingClientRect();
    return {
      x: Math.max(0, Math.min(1, (clientX - r.left) / Math.max(1, r.width))),
      y: Math.max(0, Math.min(1, (clientY - r.top) / Math.max(1, r.height))),
    };
  };

  const newItem = useCallback(
    (kind: AnnotationItem["kind"], x: number, y: number, extra: Partial<AnnotationItem> = {}) => ({
      id: newAnnotationId(),
      kind,
      x1: x,
      y1: y,
      x2: x,
      y2: y,
      color,
      stroke_width: strokeWidth,
      ...extra,
    }),
    [color, strokeWidth],
  );

  const commitText = useCallback(() => {
    const te = textEditRef.current;
    if (!te) return;
    setTextEdit(null);
    const value = te.value.trim();
    const anns = projectRef.current.annotations;
    if (te.id) {
      const existing = anns.find((a) => a.id === te.id);
      if (!existing || existing.text === value) return;
      commit(
        value
          ? anns.map((a) => (a.id === te.id ? { ...a, text: value } : a))
          : anns.filter((a) => a.id !== te.id),
      );
      return;
    }
    if (!value) return;
    const item = newItem("text", te.x, te.y, { text: value });
    commit([...anns, item]);
    setSelectedId(item.id);
  }, [commit, newItem, projectRef, setSelectedId, setTextEdit]);

  const cancelText = useCallback(() => setTextEdit(null), [setTextEdit]);

  const editText = useCallback(
    (a: AnnotationItem) => setTextEdit({ id: a.id, x: a.x1, y: a.y1, value: a.text ?? "" }),
    [setTextEdit],
  );

  const textEditKey = textEdit ? `${textEdit.id}:${textEdit.x}:${textEdit.y}` : null;
  useEffect(() => {
    if (!textEditKey) return;
    const raf = window.requestAnimationFrame(() => textInputRef.current?.focus());
    return () => window.cancelAnimationFrame(raf);
  }, [textEditKey]);

  const placeStep = (x: number, y: number) => {
    const anns = projectRef.current.annotations;
    const item = newItem("step", x, y, { step_number: nextStepNumber(anns) });
    commit([...anns, item]);
    setSelectedId(item.id);
  };

  const onStageDown = (e: SvgPointer) => {
    if (e.button !== 0) return;
    if (textEditRef.current) {
      commitText();
      return;
    }
    const p = toNorm(e.clientX, e.clientY);
    if (tool === "select") {
      setSelectedId(null);
      return;
    }
    if (tool === "step") {
      placeStep(p.x, p.y);
      return;
    }
    if (tool === "text") {
      e.preventDefault();
      setTextEdit({ id: null, x: p.x, y: p.y, value: "" });
      return;
    }
    e.currentTarget.setPointerCapture(e.pointerId);
    drawPointerRef.current = e.pointerId;
    setDraft(newItem(tool, p.x, p.y, draftExtras(tool, p, redactStyle)));
  };

  const onItemDown = (a: AnnotationItem) => (e: ReactPointerEvent<SVGElement>) => {
    if (tool !== "select" || e.button !== 0) return;
    e.stopPropagation();
    setSelectedId(a.id);
    svgRef.current?.setPointerCapture(e.pointerId);
    const p = toNorm(e.clientX, e.clientY);
    dragRef.current = {
      id: e.pointerId,
      itemId: a.id,
      startX: p.x,
      startY: p.y,
      orig: a,
      pushed: false,
    };
  };

  const onHandleDown =
    (a: AnnotationItem, handle: ResizeHandle) => (e: ReactPointerEvent<SVGElement>) => {
      if (e.button !== 0) return;
      e.stopPropagation();
      setSelectedId(a.id);
      svgRef.current?.setPointerCapture(e.pointerId);
      const p = toNorm(e.clientX, e.clientY);
      dragRef.current = {
        id: e.pointerId,
        itemId: a.id,
        startX: p.x,
        startY: p.y,
        orig: a,
        pushed: false,
        handle,
      };
    };

  const dragTo = (d: DragSession, x: number, y: number, square: boolean) => {
    const dx = x - d.startX;
    const dy = y - d.startY;
    if (!d.pushed) {
      if (Math.hypot(dx * W, dy * H) < 2) return;
      checkpoint();
      d.pushed = true;
    }
    let nextItem: AnnotationItem;
    if (d.handle) {
      const o = d.orig;
      if (d.handle === "start") {
        nextItem = { ...o, x1: x, y1: y };
      } else if (d.handle === "end") {
        nextItem = { ...o, x2: x, y2: y };
      } else {
        const minX = Math.min(o.x1, o.x2);
        const maxX = Math.max(o.x1, o.x2);
        const minY = Math.min(o.y1, o.y2);
        const maxY = Math.max(o.y1, o.y2);
        const ax = d.handle === "nw" || d.handle === "sw" ? maxX : minX;
        const ay = d.handle === "nw" || d.handle === "ne" ? maxY : minY;
        const end =
          square && (o.kind === "rect" || o.kind === "ellipse")
            ? constrainSquare(ax, ay, x, y, W, H)
            : { x, y };
        nextItem = { ...o, x1: ax, y1: ay, x2: end.x, y2: end.y };
      }
    } else {
      nextItem = moveAnnotation(d.orig, dx, dy);
    }
    commit(
      projectRef.current.annotations.map((a) => (a.id === d.itemId ? nextItem : a)),
      false,
    );
  };

  const onStageMove = (e: SvgPointer) => {
    const p = toNorm(e.clientX, e.clientY);
    const current = draftRef.current;
    if (drawPointerRef.current === e.pointerId && current) {
      setDraft(growDraft(current, p, e.shiftKey, W, H, u));
      return;
    }
    const d = dragRef.current;
    if (d && d.id === e.pointerId) dragTo(d, p.x, p.y, e.shiftKey);
  };

  const onStageUp = (e: SvgPointer) => {
    if (drawPointerRef.current === e.pointerId) {
      drawPointerRef.current = null;
      const current = draftRef.current;
      if (current && isMeaningfulDraft(current, W, H, u)) {
        commit([...projectRef.current.annotations, current]);
        setSelectedId(current.id);
      }
      setDraft(null);
    }
    if (dragRef.current?.id === e.pointerId) dragRef.current = null;
  };

  const onStageCancel = () => {
    drawPointerRef.current = null;
    dragRef.current = null;
    setDraft(null);
  };

  const visible = useMemo(
    () => (draft ? [...annotations, draft] : annotations),
    [draft, annotations],
  );

  return {
    svgRef,
    textInputRef,
    draft,
    setDraft,
    textEdit,
    setTextEdit,
    commitText,
    cancelText,
    editText,
    visible,
    onStageDown,
    onItemDown,
    onHandleDown,
    onStageMove,
    onStageUp,
    onStageCancel,
  };
}

export type ShotDrawing = ReturnType<typeof useShotDrawing>;
