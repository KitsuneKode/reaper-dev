import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { formatTimecode } from "../../lib/spring";
import {
  type AudioMixConfig,
  type CaptionStyle,
  DEFAULT_AUDIO_MIX,
  DEFAULT_CAPTION_STYLE,
  DEFAULT_WEBCAM,
  type FrameStyle,
  type SpeedRamp,
  type VideoProject,
  type VideoTrimRange,
  type WebcamConfig,
  type WebcamKeyframe,
  type WebcamLayoutMode,
  type ZoomKeyframe,
} from "../../lib/types";
import {
  applyVideoPatch,
  cutsWithSegmentAt,
  fieldsKey,
  insertZoom,
  retimeCue,
  trimAtPlayhead,
  trimEdgeAt,
  uniqueCuts,
  updateCutRangeIn,
  zoomAtPlayhead,
} from "./projectEdits";
import { markerStopsOf, trimmedDurationMs } from "./timeline";
import type { VideoPlayer } from "./useVideoPlayer";
import type { ZoomSelection } from "./useZoomSelection";
import type { UpdateProject } from "./useVideoHistory";

interface EditsDeps {
  player: VideoPlayer;
  selection: ZoomSelection;
  updateProject: UpdateProject;
  onFocusMotion: () => void;
}

const TRIM_REJECT: Record<"in" | "out", string> = {
  in: "In must come before Out",
  out: "Out must come after In",
};

const CUT_NOTICE_MS = 5000;

/** The last S cut: where it was made, what it really removed, and the trim it produced. */
export interface LastCut {
  atMs: number;
  removedMs: number;
  trim: VideoTrimRange;
}

export function useVideoEdits({
  player,
  selection,
  updateProject: commitProject,
  onFocusMotion,
}: EditsDeps) {
  const { projectRef, playheadRef, aimRef, flashOsd, seekTo, renderAt } = player;
  const { selectedIdRef, setSelectedId, setAimMode, clearSelection } = selection;
  const [lastCut, setLastCut] = useState<LastCut | null>(null);
  const lastCutTimer = useRef(0);
  useEffect(() => () => window.clearTimeout(lastCutTimer.current), []);
  const updateProject = useCallback<UpdateProject>(
    (patch, key) => {
      setLastCut(null);
      commitProject(patch, key);
    },
    [commitProject],
  );
  const previewRef = useRef<{ base: VideoProject; shown: VideoProject } | null>(null);

  const previewBase = useCallback(() => {
    const cur = previewRef.current;
    return cur && projectRef.current === cur.shown ? cur.base : projectRef.current;
  }, [projectRef]);

  const previewProject = useCallback(
    (patch: Partial<VideoProject>) => {
      const base = previewBase();
      const shown = applyVideoPatch(base, patch);
      previewRef.current = { base, shown };
      projectRef.current = shown;
    },
    [previewBase, projectRef],
  );

  const endPreview = useCallback(() => {
    const cur = previewRef.current;
    previewRef.current = null;
    if (cur && projectRef.current === cur.shown) projectRef.current = cur.base;
  }, [projectRef]);

  const cancelPreview = useCallback(() => {
    if (!previewRef.current) return;
    endPreview();
    renderAt(playheadRef.current);
  }, [endPreview, playheadRef, renderAt]);

  const addZoomAt = useCallback(
    (ms: number) => {
      const p = projectRef.current;
      const zoom = zoomAtPlayhead(ms, p.trim, `zoom-${Date.now()}`);
      if (!zoom) {
        flashOsd("Too close to the end");
        return;
      }
      updateProject({ zooms: insertZoom(p.zooms, zoom) });
      setSelectedId(zoom.id);
      onFocusMotion();
      setAimMode(true);
      flashOsd("Zoom added");
    },
    [flashOsd, onFocusMotion, projectRef, setAimMode, setSelectedId, updateProject],
  );

  const addZoomAtPlayhead = useCallback(
    () => addZoomAt(playheadRef.current),
    [addZoomAt, playheadRef],
  );

  const updateZoomRange = useCallback(
    (id: string, start_ms: number, end_ms: number) => {
      const next = projectRef.current.zooms
        .map((z) => (z.id === id ? { ...z, start_ms, end_ms, auto: false } : z))
        .toSorted((a, b) => a.start_ms - b.start_ms);
      updateProject({ zooms: next }, `zoom:${id}:range`);
    },
    [projectRef, updateProject],
  );

  const cutSpan = useCallback(
    (startMs: number, endMs: number) => {
      const trim = projectRef.current.trim;
      const a = Math.max(trim.start_ms, Math.round(startMs));
      const b = Math.min(trim.end_ms, Math.round(endMs));
      if (b - a < 200) return;
      updateProject({ trim: { ...trim, cuts: uniqueCuts([...trim.cuts, [a, b]]) } });
      flashOsd("Pause cut");
    },
    [flashOsd, projectRef, updateProject],
  );

  const addSpeedRampAtPlayhead = useCallback(
    (speed = 2) => {
      const trim = projectRef.current.trim;
      const span = 3000;
      const maxStart = Math.max(trim.start_ms, trim.end_ms - span);
      const start = Math.max(trim.start_ms, Math.min(Math.round(playheadRef.current), maxStart));
      const end = Math.min(trim.end_ms, start + span);
      if (end <= start + 250) {
        flashOsd("Clip is too short for a speed span");
        return;
      }
      const ramps = trim.speed_ramps ?? [];
      const next: SpeedRamp = { id: `ramp-${Date.now()}`, start_ms: start, end_ms: end, speed };
      updateProject({
        trim: {
          ...trim,
          speed_ramps: [...ramps, next].toSorted((a, b) => a.start_ms - b.start_ms),
        },
      });
      flashOsd(`${speed}× speed ramp added (drag edges to resize)`);
    },
    [flashOsd, playheadRef, projectRef, updateProject],
  );

  const updateSpeedRamp = useCallback(
    (id: string, patch: Partial<SpeedRamp>) => {
      const trim = projectRef.current.trim;
      const ramps: SpeedRamp[] = [];
      for (const r of trim.speed_ramps ?? []) {
        ramps.push(r.id === id ? { ...r, ...patch } : r);
      }
      ramps.sort((a, b) => a.start_ms - b.start_ms);
      updateProject({ trim: { ...trim, speed_ramps: ramps } }, fieldsKey(`ramp:${id}`, patch));
    },
    [projectRef, updateProject],
  );

  const removeSpeedRamp = useCallback(
    (id: string) => {
      const trim = projectRef.current.trim;
      updateProject({
        trim: { ...trim, speed_ramps: (trim.speed_ramps ?? []).filter((r) => r.id !== id) },
      });
      flashOsd("Speed ramp removed");
    },
    [flashOsd, projectRef, updateProject],
  );

  const addCaptionAtPlayhead = useCallback(() => {
    const p = projectRef.current;
    const cues = p.captions ?? [];
    const start = Math.max(p.trim.start_ms, Math.round(playheadRef.current));
    const nextStart = cues.find((c) => c.start_ms > start)?.start_ms ?? p.trim.end_ms;
    const end = Math.min(p.trim.end_ms, nextStart, start + 2000);
    const inside = cues.some((c) => start >= c.start_ms && start < c.end_ms);
    if (inside || end <= start + 120) {
      flashOsd("No room for caption here");
      return;
    }
    const id = `cap-${Date.now().toString(36)}`;
    updateProject({
      show_captions: true,
      captions: [
        ...cues,
        { id, start_ms: start, end_ms: end, text: "New caption", words: [] },
      ].toSorted((a, b) => a.start_ms - b.start_ms),
    });
    flashOsd("Caption added");
  }, [flashOsd, playheadRef, projectRef, updateProject]);

  const updateCaptionRange = useCallback(
    (id: string, start_ms: number, end_ms: number) => {
      const cues = (projectRef.current.captions ?? [])
        .map((c) => (c.id === id ? retimeCue(c, start_ms, end_ms) : c))
        .toSorted((a, b) => a.start_ms - b.start_ms);
      updateProject({ captions: cues }, `caption:${id}:range`);
    },
    [projectRef, updateProject],
  );

  const updateCaptionStyle = useCallback(
    (patch: Partial<CaptionStyle>) => {
      updateProject(
        {
          caption_style: {
            ...(projectRef.current.caption_style ?? DEFAULT_CAPTION_STYLE),
            ...patch,
          },
        },
        fieldsKey("caption_style", patch),
      );
    },
    [projectRef, updateProject],
  );

  const updateWebcamKeyframeRange = useCallback(
    (id: string, start_ms: number, end_ms: number) => {
      const wc = projectRef.current.webcam ?? DEFAULT_WEBCAM;
      const keyframes = [];
      for (const kf of wc.keyframes ?? []) {
        keyframes.push(kf.id === id ? { ...kf, start_ms, end_ms } : kf);
      }
      keyframes.sort((a, b) => a.start_ms - b.start_ms);
      updateProject({ webcam: { ...wc, keyframes } }, `camera:${id}:range`);
    },
    [projectRef, updateProject],
  );

  const jumpMarker = useCallback(
    (dir: -1 | 1) => {
      const stops = markerStopsOf(projectRef.current);
      if (stops.length === 0) return;
      const cur = playheadRef.current;
      const target =
        dir > 0 ? stops.find((t) => t > cur + 20) : stops.toReversed().find((t) => t < cur - 20);
      if (target === undefined) return;
      seekTo(target);
      flashOsd(`${dir > 0 ? "Next" : "Prev"} · ${formatTimecode(target)}`);
    },
    [flashOsd, playheadRef, projectRef, seekTo],
  );

  const cutAtPlayhead = useCallback(() => {
    const p = projectRef.current;
    const cuts = cutsWithSegmentAt(p.trim, playheadRef.current);
    if (!cuts) {
      flashOsd("Clip is too short to cut");
      return;
    }
    const trim = { ...p.trim, cuts };
    const removedMs = trimmedDurationMs(p.trim) - trimmedDurationMs(trim);
    if (removedMs <= 0) {
      flashOsd("Already removed");
      return;
    }
    updateProject({ trim });
    window.clearTimeout(lastCutTimer.current);
    setLastCut({ atMs: Math.round(playheadRef.current), removedMs, trim });
    lastCutTimer.current = window.setTimeout(() => setLastCut(null), CUT_NOTICE_MS);
  }, [flashOsd, playheadRef, projectRef, updateProject]);

  const deleteSelectedZoom = useCallback(() => {
    const id = selectedIdRef.current;
    if (!id) return false;
    updateProject({ zooms: projectRef.current.zooms.filter((z) => z.id !== id) });
    setSelectedId(null);
    setAimMode(false);
    flashOsd("Zoom removed");
    return true;
  }, [flashOsd, projectRef, selectedIdRef, setAimMode, setSelectedId, updateProject]);

  const setTrimPoint = useCallback(
    (side: "in" | "out") => {
      const trim = trimAtPlayhead(side, playheadRef.current, projectRef.current.trim);
      if (!trim) {
        flashOsd(TRIM_REJECT[side]);
        return;
      }
      updateProject({ trim });
      const at = side === "in" ? trim.start_ms : trim.end_ms;
      flashOsd(`${side === "in" ? "In" : "Out"} ${formatTimecode(at)}`);
    },
    [flashOsd, playheadRef, projectRef, updateProject],
  );

  const applyTrimEdge = useCallback(
    (side: "start" | "end", ms: number) => {
      const p = projectRef.current;
      const trim = trimEdgeAt(side, ms, p.trim, p.duration_ms);
      if (!trim) return;
      updateProject({ trim }, `trim:${side}`);
      seekTo(side === "start" ? trim.start_ms : trim.end_ms);
    },
    [projectRef, seekTo, updateProject],
  );

  const previewTrimEdge = useCallback(
    (side: "start" | "end", ms: number): VideoTrimRange => {
      const base = previewBase();
      const trim = trimEdgeAt(side, ms, base.trim, base.duration_ms) ?? base.trim;
      previewProject({ trim });
      seekTo(side === "start" ? trim.start_ms : trim.end_ms);
      return trim;
    },
    [previewBase, previewProject, seekTo],
  );

  const commitTrimEdge = useCallback(
    (side: "start" | "end", ms: number) => {
      endPreview();
      applyTrimEdge(side, ms);
    },
    [applyTrimEdge, endPreview],
  );

  const restoreCut = useCallback(
    (idx: number) => {
      const trim = projectRef.current.trim;
      updateProject({ trim: { ...trim, cuts: trim.cuts.filter((_, i) => i !== idx) } });
      flashOsd("Cut restored");
    },
    [flashOsd, projectRef, updateProject],
  );

  const updateCutRange = useCallback(
    (idx: number, startMs: number, endMs: number) => {
      const trim = projectRef.current.trim;
      const cuts = updateCutRangeIn(trim, idx, startMs, endMs);
      if (!cuts) return;
      updateProject({ trim: { ...trim, cuts } }, `cut:${idx}:range`);
    },
    [projectRef, updateProject],
  );

  const selectZoom = useCallback(
    (z: ZoomKeyframe, opts: { keep?: boolean } = {}) => {
      setAimMode(false);
      if (z.id === selectedIdRef.current && !opts.keep) {
        setSelectedId(null);
        return;
      }
      setSelectedId(z.id);
      onFocusMotion();
      seekTo(z.start_ms + Math.min(700, (z.end_ms - z.start_ms) / 2));
    },
    [onFocusMotion, seekTo, selectedIdRef, setAimMode, setSelectedId],
  );

  const updateSelectedZoom = useCallback(
    (patch: Partial<ZoomKeyframe>) => {
      const id = selectedIdRef.current;
      if (!id) return;
      updateProject(
        { zooms: projectRef.current.zooms.map((z) => (z.id === id ? { ...z, ...patch } : z)) },
        fieldsKey(`zoom:${id}`, patch),
      );
    },
    [projectRef, selectedIdRef, updateProject],
  );

  const aimSelectedZoom = useCallback(
    (target: { target_x: number; target_y: number }) =>
      updateSelectedZoom({ ...target, auto: false }),
    [updateSelectedZoom],
  );

  const updateWebcam = useCallback(
    (patch: Partial<WebcamConfig>) =>
      updateProject(
        { webcam: { ...(projectRef.current.webcam ?? DEFAULT_WEBCAM), ...patch } },
        "keyframes" in patch ? undefined : fieldsKey("webcam", patch),
      ),
    [projectRef, updateProject],
  );

  const setWebcamKeyframeMode = useCallback(
    (id: string, mode: WebcamLayoutMode) => {
      const wc = projectRef.current.webcam ?? DEFAULT_WEBCAM;
      const keyframes: WebcamKeyframe[] = [];
      for (const kf of wc.keyframes ?? []) keyframes.push(kf.id === id ? { ...kf, mode } : kf);
      updateProject({ webcam: { ...wc, keyframes } });
    },
    [projectRef, updateProject],
  );

  const previewWebcam = useCallback(
    (patch: Partial<WebcamConfig>) => {
      const base = previewBase();
      previewProject({ webcam: { ...(base.webcam ?? DEFAULT_WEBCAM), ...patch } });
      renderAt(playheadRef.current);
    },
    [playheadRef, previewBase, previewProject, renderAt],
  );

  const commitWebcam = useCallback(
    (patch: Partial<WebcamConfig>) => {
      endPreview();
      updateWebcam(patch);
    },
    [endPreview, updateWebcam],
  );

  const updateAudioMix = useCallback(
    (patch: Partial<AudioMixConfig>) =>
      updateProject(
        {
          audio_mix: { ...(projectRef.current.audio_mix ?? DEFAULT_AUDIO_MIX), ...patch },
          preview_audio_path: null,
        },
        fieldsKey("audio_mix", patch),
      ),
    [projectRef, updateProject],
  );

  const updateFrame = useCallback(
    (patch: Partial<FrameStyle>) =>
      updateProject(
        { frame: { ...projectRef.current.frame, ...patch } },
        fieldsKey("frame", patch),
      ),
    [projectRef, updateProject],
  );

  /** Esc's first step: out of aiming, else out of the selection. False when there was neither. */
  const escape = useCallback((): boolean => {
    if (aimRef.current) {
      setAimMode(false);
      return true;
    }
    if (selectedIdRef.current === null && selection.markIdRef.current === null) return false;
    clearSelection();
    return true;
  }, [aimRef, clearSelection, selectedIdRef, selection.markIdRef, setAimMode]);

  return useMemo(
    () => ({
      updateProject,
      addZoomAt,
      addZoomAtPlayhead,
      updateZoomRange,
      cutAtPlayhead,
      lastCut,
      cutSpan,
      addSpeedRampAtPlayhead,
      updateSpeedRamp,
      removeSpeedRamp,
      addCaptionAtPlayhead,
      updateCaptionRange,
      updateCaptionStyle,
      updateWebcamKeyframeRange,
      jumpMarker,
      deleteSelectedZoom,
      setTrimPoint,
      applyTrimEdge,
      previewTrimEdge,
      commitTrimEdge,
      cancelPreview,
      restoreCut,
      updateCutRange,
      selectZoom,
      updateSelectedZoom,
      aimSelectedZoom,
      updateWebcam,
      setWebcamKeyframeMode,
      previewWebcam,
      commitWebcam,
      updateAudioMix,
      updateFrame,
      escape,
    }),
    [
      updateProject,
      addZoomAt,
      addZoomAtPlayhead,
      updateZoomRange,
      cutAtPlayhead,
      lastCut,
      cutSpan,
      addSpeedRampAtPlayhead,
      updateSpeedRamp,
      removeSpeedRamp,
      addCaptionAtPlayhead,
      updateCaptionRange,
      updateCaptionStyle,
      updateWebcamKeyframeRange,
      jumpMarker,
      deleteSelectedZoom,
      setTrimPoint,
      applyTrimEdge,
      previewTrimEdge,
      commitTrimEdge,
      cancelPreview,
      restoreCut,
      updateCutRange,
      selectZoom,
      updateSelectedZoom,
      aimSelectedZoom,
      updateWebcam,
      setWebcamKeyframeMode,
      previewWebcam,
      commitWebcam,
      updateAudioMix,
      updateFrame,
      escape,
    ],
  );
}

export type VideoEdits = ReturnType<typeof useVideoEdits>;
