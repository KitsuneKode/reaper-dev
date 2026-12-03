import { type PointerEvent as ReactPointerEvent, useEffect, useRef, useState } from "react";
import { useTimeout } from "../../hooks/useTimeout";
import type { VideoProject, WebcamConfig } from "../../lib/types";
import { frameTiltAt, outputGeometry, untiltPoint, webcamRectAt } from "../composite";
import { HOLD_MS, TAP_SLOP_PX } from "./constants";
import {
  type BubbleRectLike,
  bubbleGrabOffset,
  bubblePositionAt,
  zoomFocusAt,
} from "./projectEdits";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";

type CanvasPointer = ReactPointerEvent<HTMLCanvasElement>;

interface PointerSession {
  id: number;
  x: number;
  y: number;
  t: number;
  moved: boolean;
  grab: { dx: number; dy: number } | null;
  resize: { cx: number; cy: number } | null;
  bubblePatch: Partial<WebcamConfig> | null;
}

const AIM_CAMERA = { scale: 1, centerX: 0.5, centerY: 0.5 };
const WEBCAM_MIN_SIZE = 0.1;
const WEBCAM_MAX_SIZE = 0.6;

function toOutput(e: CanvasPointer, p: VideoProject) {
  const r = e.currentTarget.getBoundingClientRect();
  const g = outputGeometry(p);
  return {
    ox: ((e.clientX - r.left) / Math.max(1, r.width)) * g.outW,
    oy: ((e.clientY - r.top) / Math.max(1, r.height)) * g.outH,
    g,
  };
}

function bubbleCornerHit(rect: BubbleRectLike | null, ox: number, oy: number): boolean {
  if (!rect) return false;
  const hitR = Math.max(22, rect.size * 0.16);
  const corners = [
    [rect.x, rect.y],
    [rect.x + rect.size, rect.y],
    [rect.x, rect.y + rect.size],
    [rect.x + rect.size, rect.y + rect.size],
  ] as const;
  return corners.some(([cx, cy]) => Math.hypot(ox - cx, oy - cy) <= hitR);
}

export function useStagePointer(player: VideoPlayer, edits: VideoEdits) {
  const { projectRef, playheadRef, aimRef, beginHold, endHold, holdSource, togglePlay } = player;
  const { previewWebcam, commitWebcam, cancelPreview, aimSelectedZoom } = edits;
  const sessionRef = useRef<PointerSession | null>(null);
  const [hoverCursor, setHoverCursor] = useState<"default" | "grab" | "nwse-resize">("default");
  const holdTimer = useTimeout();

  useEffect(() => {
    const onBlur = () => {
      holdTimer.cancel();
      if (sessionRef.current?.bubblePatch) cancelPreview();
      sessionRef.current = null;
    };
    window.addEventListener("blur", onBlur);
    return () => window.removeEventListener("blur", onBlur);
  }, [cancelPreview, holdTimer]);

  const onPointerDown = (e: CanvasPointer) => {
    if (e.button !== 0) return;
    const { ox, oy } = toOutput(e, projectRef.current);
    e.currentTarget.setPointerCapture(e.pointerId);
    const rect = webcamRectAt(projectRef.current, playheadRef.current);
    const isCorner = bubbleCornerHit(rect, ox, oy);
    const resize =
      isCorner && rect ? { cx: rect.x + rect.size / 2, cy: rect.y + rect.size / 2 } : null;
    const grab = resize ? null : bubbleGrabOffset(rect, ox, oy);
    const t = performance.now();
    sessionRef.current = {
      id: e.pointerId,
      x: e.clientX,
      y: e.clientY,
      t,
      moved: false,
      grab,
      resize,
      bubblePatch: null,
    };
    if (grab || resize || aimRef.current) return;
    holdTimer.start(() => {
      const s = sessionRef.current;
      if (s && !s.moved) beginHold("pointer");
    }, HOLD_MS);
  };

  const onPointerMove = (e: CanvasPointer) => {
    const s = sessionRef.current;
    if (!s) {
      if (aimRef.current) return;
      const { ox, oy } = toOutput(e, projectRef.current);
      const rect = webcamRectAt(projectRef.current, playheadRef.current);
      const next = bubbleCornerHit(rect, ox, oy)
        ? "nwse-resize"
        : bubbleGrabOffset(rect, ox, oy)
          ? "grab"
          : "default";
      setHoverCursor((cur) => (cur === next ? cur : next));
      return;
    }
    if (s.id !== e.pointerId) return;
    if (!s.moved && Math.hypot(e.clientX - s.x, e.clientY - s.y) > TAP_SLOP_PX) {
      s.moved = true;
      holdTimer.cancel();
    }
    if (!s.moved) return;
    if (s.resize) {
      const { ox, oy, g } = toOutput(e, projectRef.current);
      const half = Math.max(Math.abs(ox - s.resize.cx), Math.abs(oy - s.resize.cy));
      const size =
        Math.round(
          Math.max(WEBCAM_MIN_SIZE, Math.min(WEBCAM_MAX_SIZE, (half * 2) / Math.max(1, g.outH))) *
            100,
        ) / 100;
      s.bubblePatch = { size };
      previewWebcam(s.bubblePatch);
      return;
    }
    if (!s.grab) return;
    const { ox, oy, g } = toOutput(e, projectRef.current);
    s.bubblePatch = bubblePositionAt(ox, oy, s.grab, g);
    previewWebcam(s.bubblePatch);
  };

  const onPointerUp = (e: CanvasPointer) => {
    const s = sessionRef.current;
    sessionRef.current = null;
    holdTimer.cancel();
    if (!s || s.id !== e.pointerId) return;
    if (s.bubblePatch) {
      commitWebcam(s.bubblePatch);
      return;
    }
    if (holdSource() === "pointer") {
      endHold();
      return;
    }
    const isTap = !s.moved && performance.now() - s.t < HOLD_MS;
    if (!isTap || s.grab || s.resize) return;
    if (aimRef.current) {
      const { ox, oy, g } = toOutput(e, projectRef.current);
      const flat = untiltPoint(frameTiltAt(projectRef.current, g, AIM_CAMERA), ox, oy);
      aimSelectedZoom(zoomFocusAt(flat.x, flat.y, g));
      return;
    }
    togglePlay();
  };

  const onPointerCancel = () => {
    if (sessionRef.current?.bubblePatch) cancelPreview();
    sessionRef.current = null;
    holdTimer.cancel();
    if (holdSource() === "pointer") endHold();
  };

  return { hoverCursor, onPointerDown, onPointerMove, onPointerUp, onPointerCancel };
}
