import { useCallback, useEffect, useMemo, useState } from "react";
import { useEditorNote } from "../hooks/useEditorNote";
import { useMediaPrep } from "../hooks/useMediaPrep";
import type { ExportPreset, VideoMask, VideoMaskKind, VideoProject } from "../lib/types";
import {
  activeSocialPreset,
  DEFAULT_EXPORT_PRESET,
  type SocialPreset,
  type SocialPresetId,
} from "./video/constants";
import { initialPlayheadFrom } from "./video/projectEdits";
import type { SafeAreaPlatform } from "./video/SafeAreaOverlay";
import { defaultMaskAt } from "./video/timelineOverview";
import { useInspectorLayout } from "./video/useInspectorLayout";
import { useLiveCamera } from "./video/useLiveCamera";
import { useVideoAssets, useVideoSources } from "./video/useVideoAssets";
import { useVideoEdits } from "./video/useVideoEdits";
import { useVideoHistory } from "./video/useVideoHistory";
import { useVideoKeyboard } from "./video/useVideoKeyboard";
import { useVideoPlayer } from "./video/useVideoPlayer";
import { useVideoTasks } from "./video/useVideoTasks";
import { useZoomSelection } from "./video/useZoomSelection";
import { VideoHeader } from "./video/VideoHeader";
import { VideoInspector } from "./video/VideoInspector";
import { VideoMedia } from "./video/VideoMedia";
import { VideoStage } from "./video/VideoStage";
import { VideoTimeline } from "./video/VideoTimeline";
import { VideoTransport } from "./video/VideoTransport";
import { deriveVideoView } from "./video/view";

interface VideoEditorProps {
  project: VideoProject;
  onChange: (next: VideoProject) => void;
  onFlushSave?: (id: string) => Promise<number | undefined>;
  onBack: () => void;
  onExported?: (path: string) => void;
  canReveal?: boolean;
}

function readStoredPlayhead(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function VideoEditor({
  project,
  onChange,
  onFlushSave,
  onBack,
  onExported,
  canReveal = false,
}: VideoEditorProps) {
  const storageKey = `reaper:playhead:${project.id}`;
  const demo = Boolean(project.demo_mode);
  const [initialPlayhead] = useState(() =>
    initialPlayheadFrom(readStoredPlayhead(storageKey), project.trim, demo),
  );
  const view = useMemo(() => deriveVideoView(project), [project]);
  const layout = useInspectorLayout();
  const { setTab } = layout;
  const focusMotion = useCallback(() => setTab("motion"), [setTab]);
  const selection = useZoomSelection(project.zooms);
  const [rawAudioBypass, setRawAudioBypass] = useState(false);
  const [selectedMaskId, setSelectedMaskId] = useState<string | null>(null);
  const [safeArea, setSafeArea] = useState<SafeAreaPlatform>("off");
  const [uiPlayheadMs, setUiPlayheadMs] = useState(initialPlayhead);
  const sources = useVideoSources(project);
  const effectiveMixAudioSrc = rawAudioBypass ? null : sources.mixAudioSrc;
  const player = useVideoPlayer({
    project,
    initialPlayhead,
    storageKey,
    mixAudioSrc: effectiveMixAudioSrc,
    aimActive: selection.aimActive,
  });
  const showNote = useEditorNote(canReveal);
  const [exportPreset, setExportPreset] = useState<ExportPreset>(DEFAULT_EXPORT_PRESET);
  const [socialId, setSocialId] = useState<SocialPresetId | null>(null);
  const social = activeSocialPreset(socialId, project.frame.aspect, exportPreset);
  const history = useVideoHistory(player.projectRef, onChange, player.flashOsd);
  const edits = useVideoEdits({
    player,
    selection,
    updateProject: history.updateProject,
    onFocusMotion: focusMotion,
  });
  const tasks = useVideoTasks({
    projectRef: player.projectRef,
    updateProject: history.updateProject,
    showNote,
    bumpMix: sources.bumpMix,
  });
  const prep = useMediaPrep(project.id);
  const preparingPreview = Boolean(
    prep && !prep.done && !prep.ready_proxy && !project.proxy_path && !demo,
  );
  const preparingPeaks = Boolean(
    prep && !prep.done && !prep.ready_peaks && !project.peaks_path && !demo,
  );
  const assets = useVideoAssets(project, sources.videoSrc, preparingPeaks);
  const { projectRef, playheadRef, renderAt } = player;
  const { updateProject } = history;
  useEffect(() => {
    const sync = () => {
      const cur = Math.round(playheadRef.current);
      setUiPlayheadMs((prev) => (Math.abs(prev - cur) >= 40 ? cur : prev));
    };
    const interval = window.setInterval(sync, player.playing ? 100 : 250);
    return () => window.clearInterval(interval);
  }, [playheadRef, player.playing]);
  const addMask = useCallback(
    (kind: VideoMaskKind) => {
      const p = projectRef.current;
      const created = defaultMaskAt(playheadRef.current, p.duration_ms, kind);
      updateProject({ masks: [...(p.masks ?? []), created] });
      setSelectedMaskId(created.id);
    },
    [playheadRef, projectRef, updateProject],
  );
  const changeMask = useCallback(
    (id: string, patch: Partial<VideoMask>) => {
      const p = projectRef.current;
      updateProject({
        masks: (p.masks ?? []).map((m) => (m.id === id ? Object.assign({}, m, patch) : m)),
      });
    },
    [projectRef, updateProject],
  );
  const deleteMask = useCallback(
    (id: string) => {
      const p = projectRef.current;
      updateProject({ masks: (p.masks ?? []).filter((m) => m.id !== id) });
      setSelectedMaskId((cur) => (cur === id ? null : cur));
    },
    [projectRef, updateProject],
  );
  const { updateWebcam, updateFrame } = edits;
  const onCameraConnected = useCallback(() => {
    if (!projectRef.current.webcam?.enabled) updateWebcam({ enabled: true });
  }, [projectRef, updateWebcam]);
  const onCameraDisconnected = useCallback(
    () => renderAt(playheadRef.current),
    [playheadRef, renderAt],
  );
  const onCameraError = useCallback((text: string) => showNote({ text, error: true }), [showNote]);
  const camera = useLiveCamera({
    webcamVideoRef: player.webcamVideoRef,
    onConnected: onCameraConnected,
    onDisconnected: onCameraDisconnected,
    onError: onCameraError,
  });
  const onSocialPreset = useCallback(
    (next: SocialPreset) => {
      setSocialId(next.id);
      setExportPreset(next.preset);
      updateFrame({ aspect: next.aspect });
    },
    [updateFrame],
  );
  const { frames, peaks } = assets;
  const inspectorContext = useMemo(
    () => ({
      project,
      view,
      edits,
      selection,
      player,
      camera,
      tasks,
      frames,
      social,
      onSocialPreset,
      playheadMs: uiPlayheadMs,
      rawAudioBypass,
      onToggleRawAudioBypass: setRawAudioBypass,
      selectedMaskId,
      onSelectMask: setSelectedMaskId,
      onAddMask: addMask,
      onChangeMask: changeMask,
      onDeleteMask: deleteMask,
      safeArea,
      onChangeSafeArea: setSafeArea,
    }),
    [
      project,
      view,
      edits,
      selection,
      player,
      camera,
      tasks,
      frames,
      social,
      onSocialPreset,
      uiPlayheadMs,
      rawAudioBypass,
      selectedMaskId,
      addMask,
      changeMask,
      deleteMask,
      safeArea,
    ],
  );

  useVideoKeyboard({
    playbackDisabled: preparingPreview,
    undo: history.undo,
    redo: history.redo,
    togglePlay: player.togglePlay,
    stepFrames: player.stepFrames,
    shuttle: player.shuttle,
    isMoving: player.isMoving,
    beginHold: player.beginHold,
    endHold: player.endHold,
    holdSource: player.holdSource,
    playhead: () => player.playheadRef.current,
    seekTo: player.seekTo,
    flashOsd: player.flashOsd,
    volume: player.currentVolume,
    setVolume: (v) => player.setVolumeBoth(v),
    togglePip: () => void player.togglePip(),
    toggleMute: player.toggleMute,
    toggleFullscreen: player.toggleFullscreen,
    setTrimPoint: edits.setTrimPoint,
    cutAtPlayhead: edits.cutAtPlayhead,
    addZoomAtPlayhead: edits.addZoomAtPlayhead,
    addSpeedRampAtPlayhead: edits.addSpeedRampAtPlayhead,
    addCaptionAtPlayhead: edits.addCaptionAtPlayhead,
    jumpMarker: edits.jumpMarker,
    deleteSelectedZoom: edits.deleteSelectedZoom,
    escape: edits.escape,
  });

  return (
    <div className="ve" data-inspector={layout.visible ? "open" : "closed"}>
      <VideoMedia
        player={player}
        sources={rawAudioBypass ? { ...sources, mixAudioSrc: null } : sources}
        liveCamActive={camera.active}
        monitorTracks={view.monitorTracks}
        demo={demo}
      />
      <VideoHeader
        project={project}
        history={history}
        canReveal={canReveal}
        exportPreset={exportPreset}
        social={social}
        onExportPresetChange={setExportPreset}
        inspectorOpen={layout.open}
        onToggleInspector={() => layout.setOpen((o) => !o)}
        onBack={onBack}
        onNote={showNote}
        onFlushSave={onFlushSave}
        onExported={onExported}
      />
      <div className="ve-body">
        <section className="ve-player" aria-label="Player">
          <VideoStage
            player={player}
            edits={edits}
            geo={view.geo}
            aimZoom={selection.aimActive ? selection.selectedZoom : null}
            prep={preparingPreview ? prep : null}
            masks={project.masks}
            playheadMs={uiPlayheadMs}
            selectedMaskId={selectedMaskId}
            onSelectMask={setSelectedMaskId}
            onChangeMask={changeMask}
            onDeleteMask={deleteMask}
            safeArea={safeArea}
          />
          <VideoTransport
            player={player}
            project={project}
            initialPlayhead={initialPlayhead}
            disabled={preparingPreview}
            onSpeedChange={(speed) => history.updateProject({ trim: { ...project.trim, speed } })}
          />
        </section>
        <VideoInspector
          visible={layout.visible}
          tab={layout.tab}
          onTabChange={layout.setTab}
          context={inspectorContext}
        />
        <VideoTimeline
          project={project}
          view={view}
          player={player}
          selection={selection}
          edits={edits}
          tasks={tasks}
          peaks={peaks}
          frames={frames}
          videoSrc={sources.videoSrc}
          playheadMs={uiPlayheadMs}
        />
      </div>
    </div>
  );
}
