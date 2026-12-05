import type { MenuSpec } from "../../lib/menuModel";
import { type TimelineMenuActions, timelineMenu, timelineTargetOf } from "./timelineMenu";
import type { MarkEdits } from "./useMarkEdits";
import type { TimelineEdits } from "./useTimelineEdits";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";
import type { ZoomSelection } from "./useZoomSelection";

interface TimelineMenuDeps {
  player: VideoPlayer;
  edits: VideoEdits;
  marks: MarkEdits;
  selection: ZoomSelection;
  spans: TimelineEdits;
  msAtClientX: (clientX: number) => number;
  voiceMuted: boolean;
  hasTakes: boolean;
}

/**
 * What a right-click on the timeline offers, wired to the editor. A right-click on a zoom
 * or a mark selects it first, so the inspector shows what the menu acts on.
 */
export function useTimelineMenu(d: TimelineMenuDeps) {
  const { player, edits, marks, spans } = d;
  const actions: TimelineMenuActions = {
    seek: player.seekTo,
    cutAt: (ms) => {
      player.seekTo(ms);
      edits.cutAtPlayhead();
    },
    trimAt: (side, ms) => {
      player.seekTo(ms);
      edits.setTrimPoint(side);
    },
    addZoomAt: edits.addZoomAt,
    addRampAt: (ms) => {
      player.seekTo(ms);
      edits.addSpeedRampAtPlayhead();
    },
    addCaptionAt: (ms) => {
      player.seekTo(ms);
      edits.addCaptionAtPlayhead();
    },
    addMarkAt: marks.addMarkAt,
    toggleMute: player.toggleMute,
    toggleVoiceMute: () => edits.updateAudioMix({ voiceover_mute: !d.voiceMuted }),
    openZoom: (id) => {
      const z = player.projectRef.current.zooms.find((x) => x.id === id);
      if (z) edits.selectZoom(z, { keep: true });
    },
    selectMark: marks.selectMark,
    duplicate: spans.duplicate,
    remove: spans.remove,
    setZoomScale: spans.setZoomScale,
    setRampSpeed: (id, speed) => edits.updateSpeedRamp(id, { speed }),
    setCameraMode: edits.setWebcamKeyframeMode,
    setMarkStyle: spans.setMarkStyle,
    restoreCut: edits.restoreCut,
    cutSpan: edits.cutSpan,
  };
  return (el: Element, clientX: number): MenuSpec | null => {
    const target = timelineTargetOf(el, Math.round(d.msAtClientX(clientX)));
    if (!target) return null;
    if (target.kind === "zoom") d.selection.setSelectedId(target.id);
    if (target.kind === "mark") d.selection.setMarkId(target.id);
    return timelineMenu(
      target,
      {
        project: player.projectRef.current,
        muted: player.muted,
        voiceMuted: d.voiceMuted,
        hasTakes: d.hasTakes,
      },
      actions,
    );
  };
}
