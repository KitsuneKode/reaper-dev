import { warmStudioChunks, whenIdle } from "./lib/chunks";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { type TourName, tourSeen } from "./lib/tours";
import { lazy, Suspense, useCallback, useEffect, useState } from "react";
import { Skeleton } from "./components/ui/skeleton";
import { CommandPalette } from "./components/CommandPalette";
import { ConnectionBanner } from "./components/ConnectionBanner";
import { ExportJobToasts } from "./components/ExportJobs";
import { StudioView } from "./components/StudioView";
import { Toaster } from "./components/ui/sonner";
import { TooltipProvider } from "./components/ui/tooltip";
import { DevDataToggle } from "./components/DevDataToggle";
import { useAppearance } from "./hooks/useAppearance";
import { useCaptureActions } from "./hooks/useCaptureActions";
import { useCaptureSettings } from "./hooks/useCaptureSettings";
import { useProjectActions } from "./hooks/useProjectActions";
import { useRecordingStatus } from "./hooks/useRecordingStatus";
import { openFolderTarget } from "./hooks/useRevealInFiles";
import { useStudioLibrary } from "./hooks/useStudioLibrary";
import { useToast } from "./hooks/useToast";
import { errorText } from "./lib/dom";
import { folderRevealTarget, type LibrarySpace } from "./lib/files";

const FloatingPill = lazy(() =>
  import("./components/FloatingPill").then((mod) => ({ default: mod.FloatingPill })),
);
const ShortcutsDialog = lazy(() =>
  import("./components/ShortcutsDialog").then((mod) => ({ default: mod.ShortcutsDialog })),
);
const Tour = lazy(() => import("./components/Tour").then((mod) => ({ default: mod.Tour })));

const Agentation =
  import.meta.env.DEV && import.meta.env.VITE_AGENTATION !== "0"
    ? lazy(() => import("agentation").then((mod) => ({ default: mod.Agentation })))
    : null;

function readPillOnly(): boolean {
  return (
    typeof window !== "undefined" &&
    new URLSearchParams(window.location.search).get("view") === "pill"
  );
}

export function App() {
  const [isPillOnly] = useState(readPillOnly);
  const appearance = useAppearance();
  const { showToast, dismissToast } = useToast();
  const recording = useRecordingStatus();
  const library = useStudioLibrary({
    enabled: !isPillOnly,
    showToast,
    refreshStatus: recording.refresh,
  });
  const actions = useProjectActions({ library, showToast, dismissToast });
  useEffect(() => (isPillOnly ? undefined : warmStudioChunks()), [isPillOnly]);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [tour, setTour] = useState<TourName | null>(null);
  const showShortcuts = useCallback(() => setShortcutsOpen(true), []);
  const closeTour = useCallback(() => setTour(null), []);
  const openId = library.activeProject?.id ?? null;
  const [tourScreen, setTourScreen] = useState(openId);
  if (tourScreen !== openId) {
    setTourScreen(openId);
    setTour(null);
  }
  const tourContext: TourName = library.activeProject?.kind === "video" ? "editor" : "library";
  const replayTour = useCallback(() => setTour(tourContext), [tourContext]);
  const inScreenshot = library.activeProject?.kind === "screenshot";
  useEffect(() => {
    if (isPillOnly || inScreenshot || tourSeen(tourContext)) return;
    return whenIdle(() => setTour((t) => t ?? tourContext), 1200);
  }, [isPillOnly, inScreenshot, tourContext]);
  const settings = useCaptureSettings(!isPillOnly);
  const capture = useCaptureActions({
    settings,
    recording,
    onCaptured: actions.addCapture,
    showToast,
  });
  const { projects } = library;
  const { lastExportPath } = actions;
  const revealFolder = useCallback(
    (space: LibrarySpace) =>
      void openFolderTarget(folderRevealTarget(space, projects, lastExportPath)).catch((err) =>
        showToast(errorText(err, "Couldn’t open the folder. Try again."), { error: true }),
      ),
    [projects, lastExportPath, showToast],
  );

  if (isPillOnly) {
    return (
      <TooltipProvider>
        <div className="flex size-full items-center justify-center bg-transparent p-3">
          <Suspense fallback={null}>
            <FloatingPill
              standalone
              mode={settings.mode}
              source={settings.source}
              micEnabled={settings.micEnabled}
              webcamEnabled={settings.webcamEnabled}
              autoZoom={settings.autoZoom}
              status={recording.status}
              busy={capture.busy}
              onModeChange={settings.setMode}
              onSourceChange={settings.setSource}
              onToggleMic={settings.toggleMic}
              onToggleWebcam={settings.toggleWebcam}
              onToggleAutoZoom={settings.toggleAutoZoom}
              onPrimaryAction={capture.primaryAction}
              onTogglePause={capture.togglePause}
            />
          </Suspense>
        </div>
      </TooltipProvider>
    );
  }

  return (
    <TooltipProvider>
      <div className="app-root">
        <ErrorBoundary
          resetKey={library.activeProject?.id ?? "library"}
          onBack={() => library.setActiveId(null)}
        >
          <Suspense fallback={<Skeleton className="flex-1" aria-busy="true" />}>
            <StudioView
              library={library}
              actions={actions}
              settings={settings}
              capture={capture}
              appearance={appearance}
              status={recording.status}
              showToast={showToast}
            />
          </Suspense>
        </ErrorBoundary>
        {import.meta.env.DEV && <DevDataToggle />}
        <CommandPalette
          projects={projects}
          activeProject={library.activeProject}
          canReveal={library.capabilities.bridge_connected}
          theme={appearance.theme}
          busy={capture.busy}
          recording={recording.status.recording}
          onRecord={capture.quickRecord}
          onScreenshot={capture.quickScreenshot}
          onOpenProject={library.setActiveId}
          onThemeChange={appearance.setTheme}
          onExport={(id, preset) => void actions.exportProject(id, preset)}
          onRevealFolder={revealFolder}
          onShowShortcuts={showShortcuts}
          onShowTour={replayTour}
        />
        {shortcutsOpen && (
          <Suspense fallback={null}>
            <ShortcutsDialog open={shortcutsOpen} onOpenChange={setShortcutsOpen} />
          </Suspense>
        )}
        {tour && (
          <Suspense fallback={null}>
            <Tour name={tour} onClose={closeTour} />
          </Suspense>
        )}
        <Toaster theme={appearance.theme} position="top-center" offset={64} />
        <ExportJobToasts openProjectId={library.activeProject?.id ?? null} />
        <ConnectionBanner />
        {Agentation && (
          <Suspense fallback={null}>
            <Agentation />
          </Suspense>
        )}
      </div>
    </TooltipProvider>
  );
}
