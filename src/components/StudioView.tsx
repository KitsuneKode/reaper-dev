import { lazy, Suspense } from "react";
import type { useAppearance } from "../hooks/useAppearance";
import type { CaptureActions } from "../hooks/useCaptureActions";
import type { CaptureSettings } from "../hooks/useCaptureSettings";
import type { ProjectActions } from "../hooks/useProjectActions";
import type { StudioLibrary } from "../hooks/useStudioLibrary";
import type { ShowToast } from "../hooks/useToast";
import {
  createDemoScreenshotProject,
  createDemoVideoProject,
  DEMO_SHOT_ID,
  DEMO_VIDEO_ID,
} from "../lib/presets";
import type { RecordingStatus } from "../lib/types";
import { loadScreenshotEditor, loadVideoEditor } from "../lib/chunks";
import { Dashboard } from "./Dashboard";
import { EditorSkeleton } from "./EditorSkeleton";

const ScreenshotEditor = lazy(() =>
  loadScreenshotEditor().then((mod) => ({ default: mod.ScreenshotEditor })),
);
const VideoEditor = lazy(() => loadVideoEditor().then((mod) => ({ default: mod.VideoEditor })));

interface StudioViewProps {
  library: StudioLibrary;
  actions: ProjectActions;
  settings: CaptureSettings;
  capture: CaptureActions;
  appearance: ReturnType<typeof useAppearance>;
  status: RecordingStatus;
  showToast: ShowToast;
}

export function StudioView({
  library,
  actions,
  settings,
  capture,
  appearance,
  status,
  showToast,
}: StudioViewProps) {
  const active = library.activeProject;
  const canReveal = library.capabilities.bridge_connected;
  const back = () => library.setActiveId(null);

  if (active?.kind === "screenshot") {
    return (
      <Suspense fallback={<EditorSkeleton project={active} onBack={back} />}>
        <ScreenshotEditor
          key={active.id}
          project={active}
          onChange={actions.updateProject}
          onBack={back}
          canReveal={canReveal}
        />
      </Suspense>
    );
  }
  if (active?.kind === "video") {
    return (
      <Suspense fallback={<EditorSkeleton project={active} onBack={back} />}>
        <VideoEditor
          key={active.id}
          project={active}
          onChange={actions.updateProject}
          onFlushSave={actions.flushSave}
          onBack={back}
          canReveal={canReveal}
        />
      </Suspense>
    );
  }
  return (
    <Dashboard
      projects={library.projects}
      capabilities={library.capabilities}
      status={status}
      busy={capture.busy}
      stopState={capture.stopState}
      windows={settings.windows}
      source={settings.source}
      selectedWindow={settings.selectedWindow}
      micEnabled={settings.micEnabled}
      webcamEnabled={settings.webcamEnabled}
      autoZoom={settings.autoZoom}
      theme={appearance.theme}
      themePref={appearance.pref}
      checkingEngine={library.checkingEngine}
      lastExportPath={actions.lastExportPath}
      onThemeChange={appearance.setTheme}
      onThemePrefChange={appearance.setPref}
      onRetryEngine={() => void library.retryEngine()}
      onSourceChange={settings.changeSource}
      onSelectWindow={settings.setSelectedWindow}
      onToggleMic={settings.toggleMic}
      onToggleWebcam={settings.toggleWebcam}
      onToggleAutoZoom={settings.toggleAutoZoom}
      onOpenProject={library.setActiveId}
      onDeleteProject={actions.deleteProject}
      onDeleteProjects={actions.deleteProjects}
      onRenameProject={actions.renameProject}
      onDuplicateProject={actions.duplicateProject}
      onUpdateProject={actions.updateProject}
      onExportProject={(id) => void actions.exportProject(id)}
      onToast={showToast}
      onQuickScreenshot={capture.quickScreenshot}
      onQuickRecord={capture.quickRecord}
      onTogglePause={capture.togglePause}
      onStartReplay={capture.startReplay}
      onSaveReplay={capture.saveReplay}
      onStopReplay={capture.stopReplay}
      onOpenSampleVideo={() => actions.openSample(DEMO_VIDEO_ID, createDemoVideoProject)}
      onOpenSampleScreenshot={() => actions.openSample(DEMO_SHOT_ID, createDemoScreenshotProject)}
    />
  );
}
