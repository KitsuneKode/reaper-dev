import { useCallback, useMemo } from "react";
import { DEFAULT_WEBCAM, type RedactStyle, type VideoProject } from "../../lib/types";
import { duplicateIn, patchById, type Span, spanId, withoutId } from "./rangeEdits";
import type { MarkEdits } from "./useMarkEdits";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";
import type { ZoomSelection } from "./useZoomSelection";

export type SpanKind = "zoom" | "ramp" | "caption" | "camera" | "mark";

export const SPAN_NOUN: Record<SpanKind, string> = {
  zoom: "Zoom",
  ramp: "Speed ramp",
  caption: "Caption",
  camera: "Camera layout",
  mark: "Hidden region",
};

interface Lane {
  list: Span[];
  write: (next: Span[]) => Partial<VideoProject>;
}

/** The spans of one lane of `p` and how to write a changed lane back. */
export function laneOf(p: VideoProject, kind: SpanKind): Lane {
  switch (kind) {
    case "zoom":
      return { list: p.zooms, write: (next) => ({ zooms: next as VideoProject["zooms"] }) };
    case "ramp":
      return {
        list: p.trim.speed_ramps ?? [],
        write: (next) => ({
          trim: {
            ...p.trim,
            speed_ramps: next as NonNullable<VideoProject["trim"]["speed_ramps"]>,
          },
        }),
      };
    case "caption":
      return {
        list: p.captions ?? [],
        write: (next) => ({ captions: next as NonNullable<VideoProject["captions"]> }),
      };
    case "camera": {
      const wc = p.webcam ?? DEFAULT_WEBCAM;
      return {
        list: wc.keyframes ?? [],
        write: (next) => ({
          webcam: { ...wc, keyframes: next as NonNullable<typeof wc.keyframes> },
        }),
      };
    }
    case "mark": {
      const all = p.annotations ?? [];
      return {
        list: all.filter((m) => m.kind === "blur"),
        write: (next) => ({
          annotations: [
            ...all.filter((m) => m.kind !== "blur"),
            ...(next as NonNullable<VideoProject["annotations"]>),
          ],
        }),
      };
    }
  }
}

interface Deps {
  player: VideoPlayer;
  edits: VideoEdits;
  marks: MarkEdits;
  selection: ZoomSelection;
}

/** Duplicate, delete and retarget any span on the timeline by id, each one undo step. */
export function useTimelineEdits({ player, edits, marks, selection }: Deps) {
  const { projectRef, flashOsd } = player;
  const { updateProject } = edits;
  const { setSelectedId, setMarkId, selectedIdRef, markIdRef } = selection;

  const duplicate = useCallback(
    (kind: SpanKind, id: string): boolean => {
      const p = projectRef.current;
      const lane = laneOf(p, kind);
      const res = duplicateIn(lane.list, id, spanId(kind), p.trim.start_ms, p.trim.end_ms);
      if (!res) {
        flashOsd("No room for a copy here");
        return false;
      }
      updateProject(lane.write(res.list));
      if (kind === "zoom") setSelectedId(res.copy.id);
      if (kind === "mark") setMarkId(res.copy.id);
      flashOsd(`${SPAN_NOUN[kind]} duplicated`);
      return true;
    },
    [flashOsd, projectRef, setMarkId, setSelectedId, updateProject],
  );

  const remove = useCallback(
    (kind: SpanKind, id: string) => {
      const p = projectRef.current;
      const lane = laneOf(p, kind);
      if (!lane.list.some((s) => s.id === id)) return;
      updateProject(lane.write(withoutId(lane.list, id)));
      if (kind === "zoom" && selectedIdRef.current === id) setSelectedId(null);
      if (kind === "mark" && markIdRef.current === id) setMarkId(null);
      flashOsd(`${SPAN_NOUN[kind]} removed`);
    },
    [flashOsd, markIdRef, projectRef, selectedIdRef, setMarkId, setSelectedId, updateProject],
  );

  const duplicateSelected = useCallback((): boolean => {
    const zoom = selectedIdRef.current;
    if (zoom) return duplicate("zoom", zoom);
    const mark = markIdRef.current;
    if (mark) return duplicate("mark", mark);
    return false;
  }, [duplicate, markIdRef, selectedIdRef]);

  const setZoomScale = useCallback(
    (id: string, scale: number) =>
      updateProject({ zooms: patchById(projectRef.current.zooms, id, { scale }) }),
    [projectRef, updateProject],
  );

  const { updateMark } = marks;
  const setMarkStyle = useCallback(
    (id: string, redact_style: RedactStyle) => updateMark(id, { redact_style }),
    [updateMark],
  );

  return useMemo(
    () => ({ duplicate, remove, duplicateSelected, setZoomScale, setMarkStyle }),
    [duplicate, remove, duplicateSelected, setZoomScale, setMarkStyle],
  );
}

export type TimelineEdits = ReturnType<typeof useTimelineEdits>;
