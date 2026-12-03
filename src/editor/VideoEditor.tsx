import { useCallback, useMemo, useRef, useState } from "react";
import { useEditorNote } from "../hooks/useEditorNote";
import { isBool, readJsonPref, writeJsonPref } from "../lib/prefs";
import { DEFAULT_WEBCAM, type ExportPreset, type VideoProject } from "../lib/types";
import {
  activeFormat,
  DEFAULT_EXPORT_PRESET,
  type FormatPreset,
  frameFor,
} from "./video/constants";
import { initialPlayheadFrom } from "./video/projectEdits";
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
import type { FlushSave } from "../lib/saveQueue";

interface VideoEditorProps {
  project: VideoProject;
  onChange: (next: VideoProject) => void;
  onFlushSave?: FlushSave;
  onBack: () => void;
  onExported?: (path: string) => void;
  canReveal?: boolean;
}

const SAFE_AREA_PREF_KEY = "reaper:stage:safe-area";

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
  const sources = useVideoSources(project);
  const player = useVideoPlayer({
    project,
    initialPlayhead,
    storageKey,
    mixAudioSrc: sources.mixAudioSrc,
    aimActive: selection.aimActive,
  });
  const showNote = useEditorNote(canReveal);
  const [exportPreset, setExportPreset] = useState<ExportPreset>(DEFAULT_EXPORT_PRESET);
  const format = activeFormat(project.format, project.frame.aspect);
  const [safeArea, setSafeAreaState] = useState(() =>
    readJsonPref(SAFE_AREA_PREF_KEY, isBool, true),
  );
  const onSafeArea = useCallback((visible: boolean) => {
    setSafeAreaState(visible);
    writeJsonPref(SAFE_AREA_PREF_KEY, visible);
  }, []);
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
  const assets = useVideoAssets(project, sources.videoSrc);
  const { projectRef, playheadRef, renderAt } = player;
  const { updateWebcam } = edits;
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
  const { updateProject } = history;
  const onFormat = useCallback(
    (next: FormatPreset) => {
      const current = projectRef.current;
      const webcam = current.webcam ?? DEFAULT_WEBCAM;
      setExportPreset((p) => (p === "gif" ? "share" : p));
      updateProject({
        format: next.id,
        frame: frameFor(next, current.frame),
        webcam: { ...webcam, ...next.webcam },
      });
    },
    [projectRef, updateProject],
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
      format,
      onFormat,
      safeArea,
      onSafeArea,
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
      format,
      onFormat,
      safeArea,
      onSafeArea,
    ],
  );

  const voiceToggle = useRef<(() => void) | null>(null);
  useVideoKeyboard({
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
    toggleVoiceOver: () => voiceToggle.current?.(),
    jumpMarker: edits.jumpMarker,
    deleteSelectedZoom: edits.deleteSelectedZoom,
    escape: edits.escape,
  });

  return (
    <div className="ve" data-inspector={layout.visible ? "open" : "closed"}>
      <VideoMedia
        player={player}
        sources={sources}
        liveCamActive={camera.active}
        monitorTracks={view.monitorTracks}
        demo={demo}
      />
      <VideoHeader
        project={project}
        history={history}
        canReveal={canReveal}
        exportPreset={exportPreset}
        format={format}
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
            format={project.format}
            safeArea={safeArea}
          />
          <VideoTransport
            player={player}
            project={project}
            initialPlayhead={initialPlayhead}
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
          onFlushSave={onFlushSave}
          voiceToggle={voiceToggle}
        />
      </div>
    </div>
  );
}
