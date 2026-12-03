import type { ReactElement } from "react";
import { Button } from "@/components/ui/button";
import type { ExportedFileEntry } from "../../lib/bridge";
import { LIBRARY_FOLDERS } from "../../lib/files";
import type { ScreenshotProject, VideoProject } from "../../lib/types";
import { ExportsGrid } from "./ExportsGrid";
import { EngineOfflineCard, LibraryEmpty, ReplayStrip, SpaceHeading } from "./LibraryParts";
import { type LibraryView, libraryView } from "./model";
import { RecordingCard } from "./RecordingCard";
import { ScreenshotCard } from "./ScreenshotCard";
import type { DashboardProps, Space } from "./types";

interface LibraryContentProps extends DashboardProps {
  space: Space;
  query: string;
  onClearQuery: () => void;
  recordings: VideoProject[];
  shots: ScreenshotProject[];
  exportFiles: ExportedFileEntry[];
  exportsDir: string;
  onRefreshExports: () => void;
  onDeleteExport: (name: string) => void;
  totals: Record<Space, number>;
}

function NoMatches({ space, query, onClearQuery }: LibraryContentProps) {
  const q = query.trim();
  return (
    <LibraryEmpty
      title="No matches"
      body={
        space === "screenshot"
          ? `No screenshot title or recognised text contains “${q}”.`
          : space === "exports"
            ? `No exported file matches “${q}”.`
            : `No recording is called “${q}”.`
      }
      actions={
        <Button variant="secondary" onClick={onClearQuery}>
          Clear search
        </Button>
      }
    />
  );
}

function EmptyLibrary(props: LibraryContentProps) {
  const folder = LIBRARY_FOLDERS[props.space].path;
  if (props.space === "exports") {
    return (
      <LibraryEmpty
        title="No exports yet"
        body={`Finished videos and clips you export from Studio appear right here and save to ${folder}.`}
        actions={
          <Button variant="secondary" onClick={props.onRefreshExports}>
            Refresh folder
          </Button>
        }
      />
    );
  }
  const video = props.space === "video";
  return (
    <LibraryEmpty
      title={video ? "No recordings yet" : "No screenshots yet"}
      body={
        video
          ? `Press Record in the header or on the desktop pill. Each take lands here, ready to edit; exports save to ${folder}.`
          : `Press Capture in the header or on the desktop pill. Click a shot to copy it; files save to ${folder}.`
      }
      actions={
        <Button
          variant="secondary"
          onClick={video ? props.onOpenSampleVideo : props.onOpenSampleScreenshot}
        >
          Open a sample
        </Button>
      }
    />
  );
}

function RecordingGrid(props: LibraryContentProps) {
  const canReveal = props.capabilities.bridge_connected;
  return (
    <>
      <SpaceHeading count={props.recordings.length} total={props.totals.video} noun="recording" />
      <ul className="rec-grid">
        {props.recordings.map((p) => (
          <RecordingCard
            key={p.id}
            project={p}
            canReveal={canReveal}
            onOpen={() => props.onOpenProject(p.id)}
            onExport={() => props.onExportProject(p.id)}
            onDelete={() => props.onDeleteProject(p.id)}
            onToast={props.onToast}
          />
        ))}
      </ul>
    </>
  );
}

function ShotSheet(props: LibraryContentProps) {
  const canReveal = props.capabilities.bridge_connected;
  return (
    <>
      <SpaceHeading
        count={props.shots.length}
        total={props.totals.screenshot}
        noun="screenshot"
        hint="Click to copy · double-click to edit · drag out to share"
      />
      <ul className="shot-sheet">
        {props.shots.map((p) => (
          <ScreenshotCard
            key={p.id}
            project={p}
            canReveal={canReveal}
            onOpen={() => props.onOpenProject(p.id)}
            onDelete={() => props.onDeleteProject(p.id)}
            onUpdate={props.onUpdateProject}
            onToast={props.onToast}
          />
        ))}
      </ul>
    </>
  );
}

function ExportsSpace(props: LibraryContentProps) {
  return (
    <ExportsGrid
      files={props.exportFiles}
      total={props.totals.exports}
      exportsDir={props.exportsDir}
      canReveal={props.capabilities.bridge_connected}
      onRefresh={props.onRefreshExports}
      onDelete={props.onDeleteExport}
      onToast={props.onToast}
    />
  );
}

const VIEWS: Record<Space, Record<LibraryView, (p: LibraryContentProps) => ReactElement>> = {
  video: { grid: RecordingGrid, "no-matches": NoMatches, empty: EmptyLibrary },
  screenshot: { grid: ShotSheet, "no-matches": NoMatches, empty: EmptyLibrary },
  exports: { grid: ExportsSpace, "no-matches": NoMatches, empty: EmptyLibrary },
};

export function LibraryContent(props: LibraryContentProps) {
  const visible =
    props.space === "video"
      ? props.recordings.length
      : props.space === "exports"
        ? props.exportFiles.length
        : props.shots.length;
  const View = VIEWS[props.space][libraryView(visible, props.query)];
  return (
    <main className="lib-main scroll-y">
      {!props.capabilities.bridge_connected && (
        <EngineOfflineCard checking={props.checkingEngine} onRetry={props.onRetryEngine} />
      )}
      {props.status.replay_active && (
        <ReplayStrip onSave={props.onSaveReplay} onStop={props.onStopReplay} />
      )}
      <View {...props} />
    </main>
  );
}
