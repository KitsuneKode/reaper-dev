import { memo, type RefObject, useEffect, useMemo, useState } from "react";
import { fileName } from "../../lib/files";
import type { FlushSave } from "../../lib/saveQueue";
import type { ChapterMarker, VideoProject, VideoTrimRange } from "../../lib/types";
import { HOVER_W } from "./constants";
import { buildWave, detectQuietSpans, pctOf, silenceSummary, snapTargetsOf } from "./timeline";
import {
  AudioTrackRow,
  OverlayTrackRow,
  type RangeDragConfig,
  TimelineRuler,
  type TrackGeometry,
  type TrimHandlers,
  VideoTrackRow,
  VoiceOverTrackRow,
  ZoomTrackRow,
} from "./TimelineTracks";
import { TimelineToolbar } from "./TimelineToolbar";
import { useTimelineHover, useTimelineScrub, useTrackLayout } from "./useTimeline";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";
import type { VideoTasks } from "./useVideoTasks";
import { useMicDevices } from "./useMicDevices";
import { useVoiceOver, useVoiceOverPlayback } from "./useVoiceOver";
import { migrateTakes } from "./voiceover";
import type { ZoomSelection } from "./useZoomSelection";
import type { VideoView } from "./view";

interface VideoTimelineProps {
  project: VideoProject;
  view: VideoView;
  player: VideoPlayer;
  selection: ZoomSelection;
  edits: VideoEdits;
  tasks: VideoTasks;
  peaks: number[] | null;
  frames: string[];
  videoSrc: string | null;
  onFlushSave?: FlushSave;
  /** Set to the voice-over's start/stop, for the V key. */
  voiceToggle?: RefObject<(() => void) | null>;
}

const NO_CHAPTERS: ChapterMarker[] = [];

function audioLabelOf(project: VideoProject): string {
  return project.audio_tracks?.length ? project.audio_tracks.join(" + ") : "Voice · System audio";
}

export const VideoTimeline = memo(function VideoTimeline({
  project,
  view,
  player,
  selection,
  edits,
  tasks,
  peaks,
  frames,
  videoSrc,
  onFlushSave,
  voiceToggle,
}: VideoTimelineProps) {
  const layout = useTrackLayout(player);
  const mics = useMicDevices();
  const voice = useVoiceOver({
    projectId: project.id,
    player,
    edits,
    deviceId: mics.deviceId,
    onFlushSave,
  });
  useEffect(() => {
    if (!voiceToggle) return;
    voiceToggle.current = voice.toggle;
    return () => {
      voiceToggle.current = null;
    };
  }, [voiceToggle, voice.toggle]);
  const takes = useMemo(
    () => migrateTakes(project.audio_mix?.voiceovers, project.trim),
    [project.audio_mix?.voiceovers, project.trim],
  );
  const track = {
    voiceover_mute: project.audio_mix?.voiceover_mute,
    voiceover_solo: project.audio_mix?.voiceover_solo,
  };
  useVoiceOverPlayback(
    takes,
    player,
    voice.phase.kind === "idle" && !project.preview_audio_path,
    track,
  );
  const liveTake =
    voice.phase.kind === "recording"
      ? { startMs: voice.phase.startMs, lengthMs: voice.elapsed }
      : null;
  const takeActions = useMemo(
    () => ({
      onChoose: voice.choose,
      onGain: voice.setGain,
      onRemove: voice.remove,
      onTrim: voice.trimTake,
    }),
    [voice.choose, voice.setGain, voice.remove, voice.trimTake],
  );
  const showVoiceTrack = takes.length > 0 || voice.phase.kind !== "idle";
  const hover = useTimelineHover(player, layout.msAtClientX);
  const scrub = useTimelineScrub(player, layout.msAtClientX, hover);
  const [dragTrim, setDragTrim] = useState<VideoTrimRange | null>(null);
  const [snapMs, setSnapMs] = useState<number | null>(null);
  const trim = dragTrim ?? project.trim;
  const { totalDur } = view;
  const { trackWidth, msAtClientX } = layout;
  const geo = useMemo<TrackGeometry>(
    () => ({
      totalDur,
      trackWidth,
      trimStartPx: (trim.start_ms / totalDur) * trackWidth,
      trimWidthPx: Math.max(1, ((trim.end_ms - trim.start_ms) / totalDur) * trackWidth),
    }),
    [totalDur, trackWidth, trim.start_ms, trim.end_ms],
  );
  const wave = useMemo(
    () => buildWave(peaks, geo.trimWidthPx, trim, totalDur),
    [peaks, geo.trimWidthPx, trim, totalDur],
  );
  const quietSpans = useMemo(
    () => detectQuietSpans(peaks, totalDur, trim),
    [peaks, totalDur, trim],
  );
  const { previewTrimEdge, commitTrimEdge, cancelPreview, applyTrimEdge } = edits;
  const { projectRef, playheadRef, setPlayingBoth } = player;
  const dragConfig = useMemo<RangeDragConfig>(
    () => ({
      msAtClientX,
      boundStart: trim.start_ms,
      boundEnd: trim.end_ms,
      snapTargets: () => snapTargetsOf(projectRef.current, playheadRef.current),
      onSnapChange: setSnapMs,
      onGrab: () => setPlayingBoth(false),
    }),
    [msAtClientX, trim.start_ms, trim.end_ms, projectRef, playheadRef, setPlayingBoth],
  );
  const trimHandlers = useMemo<TrimHandlers>(
    () => ({
      msAtClientX,
      onPreview: (side, ms) => setDragTrim(previewTrimEdge(side, ms)),
      onCommit: (side, ms) => {
        setDragTrim(null);
        commitTrimEdge(side, ms);
      },
      onCancel: () => {
        setDragTrim(null);
        cancelPreview();
      },
      onNudge: (side, step) => {
        const t = projectRef.current.trim;
        applyTrimEdge(side, (side === "start" ? t.start_ms : t.end_ms) + step);
      },
      onGrab: () => setPlayingBoth(false),
    }),
    [
      msAtClientX,
      previewTrimEdge,
      commitTrimEdge,
      cancelPreview,
      applyTrimEdge,
      projectRef,
      setPlayingBoth,
    ],
  );

  return (
    <section ref={hover.panelRef} className="ve-timeline" aria-label="Timeline">
      {videoSrc && (
        <video
          ref={hover.videoRef}
          src={videoSrc}
          crossOrigin="anonymous"
          className="hidden"
          muted
          playsInline
          preload="auto"
          onSeeked={hover.onVideoSeeked}
        />
      )}
      <div ref={hover.cardRef} className="tl-hover" style={{ width: HOVER_W }} aria-hidden="true">
        <canvas ref={hover.canvasRef} />
        <div className="tl-hover-meta">
          <span ref={hover.timeRef} className="mono" />
          <span ref={hover.titleRef} className="truncate ink-3" />
        </div>
      </div>

      <TimelineToolbar
        edits={edits}
        tasks={tasks}
        hasSelection={selection.selectedZoom !== null}
        summary={silenceSummary(trim, Boolean(project.demo_mode))}
        tlZoom={layout.tlZoom}
        onZoom={layout.setTimelineZoom}
        voice={voice}
        mics={mics}
        hasTakes={takes.length > 0}
        track={track}
      />

      <div className="ve-tl-body">
        <div ref={player.tlScrollRef} className="ve-tl-scroll">
          <div
            ref={layout.tracksRef}
            className="ve-tl-content"
            style={{ width: `${layout.tlZoom * 100}%` }}
            onPointerDown={scrub.onPointerDown}
            onPointerMove={scrub.onPointerMove}
            onPointerUp={scrub.onPointerUp}
            onPointerCancel={scrub.onPointerUp}
            onPointerLeave={hover.hide}
          >
            <TimelineRuler
              totalDur={totalDur}
              trackWidth={trackWidth}
              chapters={project.chapters ?? NO_CHAPTERS}
              switches={view.monitorSwitches}
              transitionMs={view.monitorTransitionMs}
            />
            <VideoTrackRow
              width={project.width}
              height={project.height}
              trim={trim}
              geo={geo}
              frames={frames}
              switches={view.monitorSwitches}
              handlers={trimHandlers}
              dragConfig={dragConfig}
              onRestoreCut={edits.restoreCut}
              onUpdateRamp={edits.updateSpeedRamp}
            />
            <AudioTrackRow
              label={audioLabelOf(project)}
              geo={geo}
              wave={wave}
              muted={player.muted}
              cuts={trim.cuts}
              quietSpans={quietSpans}
              onCutQuiet={edits.cutSpan}
            />
            {showVoiceTrack && (
              <VoiceOverTrackRow
                clips={takes}
                trim={trim}
                geo={geo}
                live={liveTake}
                analyser={voice.analyser}
                muted={Boolean(track.voiceover_mute)}
                dragConfig={dragConfig}
                actions={takeActions}
              />
            )}
            <ZoomTrackRow
              zooms={project.zooms}
              geo={geo}
              musicName={fileName(view.audioMix.music_path)}
              ducked={view.audioMix.auto_duck_music}
              selectedId={selection.selectedId}
              dragConfig={dragConfig}
              onSelect={edits.selectZoom}
              onClear={selection.clearSelection}
              onUpdateRange={edits.updateZoomRange}
              onAddAt={edits.addZoomAt}
            />
            <OverlayTrackRow
              captions={project.captions ?? []}
              webcamKeyframes={project.webcam?.keyframes ?? []}
              geo={geo}
              dragConfig={dragConfig}
              onSeek={player.seekTo}
              onUpdateCaptionRange={edits.updateCaptionRange}
              onUpdateWebcamRange={edits.updateWebcamKeyframeRange}
            />
            {snapMs !== null && (
              <div
                className="ve-snap-line"
                style={{ left: pctOf(snapMs, totalDur) }}
                aria-hidden="true"
              />
            )}
            <div ref={player.playheadElRef} className="ve-playhead" />
          </div>
        </div>
      </div>
    </section>
  );
});
