import { type KeyboardEvent, type MouseEvent, type ReactElement, useCallback, useRef } from "react";
import type { MenuSpec } from "../../lib/menuModel";
import { ScopedContextMenu } from "../ScopedContextMenu";
import { rememberGridPlace, useGridWindow } from "@/hooks/useGridWindow";
import { Button } from "@/components/ui/button";
import { LIBRARY_FOLDERS } from "../../lib/files";
import type { ScreenshotProject, VideoProject } from "../../lib/types";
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
  totals: Record<Space, number>;
  selectedIds: ReadonlySet<string>;
  /** Handles a Ctrl or Shift click on a card as a pick; false lets the click open it. */
  onPick: (id: string, e: MouseEvent) => boolean;
  resolveMenu: (target: Element) => MenuSpec | null;
  onLibraryKey: (e: KeyboardEvent<HTMLElement>) => void;
  onClearSelection: () => void;
  onDeleteSelection: () => void;
}

function NoMatches({ space, query, onClearQuery }: LibraryContentProps) {
  const q = query.trim();
  return (
    <LibraryEmpty
      title="No matches"
      body={
        space === "screenshot"
          ? `No screenshot title or recognised text contains “${q}”.`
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
  const video = props.space === "video";
  const folder = LIBRARY_FOLDERS[props.space].path;
  const openSample = video ? props.onOpenSampleVideo : props.onOpenSampleScreenshot;
  if (!props.capabilities.bridge_connected) {
    return (
      <LibraryEmpty
        plate
        title={video ? "No recordings here yet" : "No screenshots here yet"}
        body={
          video
            ? "Open a sample to try the editor while the engine is offline."
            : "Open a sample to try marking up a shot while the engine is offline."
        }
        actions={<Button onClick={openSample}>Open a sample</Button>}
      />
    );
  }
  return (
    <LibraryEmpty
      plate
      title={video ? "No recordings yet" : "No screenshots yet"}
      body={
        video
          ? `Press Record in the header or on the desktop pill. Each take lands here, ready to edit; exports save to ${folder}.`
          : `Press Screenshot in the header or on the desktop pill. Click a shot to copy it; files save to ${folder}.`
      }
      actions={
        <Button variant="secondary" onClick={openSample}>
          Open a sample
        </Button>
      }
    />
  );
}

function RecordingGrid(props: LibraryContentProps) {
  const canReveal = props.capabilities.bridge_connected;
  const { recordings } = props;
  const listRef = useRef<HTMLUListElement>(null);
  const indexOf = useCallback(
    (id: string) => recordings.findIndex((p) => p.id === id),
    [recordings],
  );
  const slice = useGridWindow({
    count: recordings.length,
    memoryKey: "video",
    listRef,
    indexOf,
  });
  return (
    <>
      <SpaceHeading
        count={recordings.length}
        total={props.totals.video}
        noun="recording"
        selected={props.selectedIds.size}
        onClearSelection={props.onClearSelection}
        onDeleteSelection={props.onDeleteSelection}
      />
      <ul
        ref={listRef}
        className="rec-grid"
        style={{ paddingTop: slice.padTop, paddingBottom: slice.padBottom }}
      >
        {recordings.slice(slice.start, slice.end).map((p) => (
          <RecordingCard
            key={p.id}
            project={p}
            canReveal={canReveal}
            selected={props.selectedIds.has(p.id)}
            onPick={(e) => props.onPick(p.id, e)}
            onOpen={() => {
              rememberGridPlace("video", listRef.current, p.id);
              props.onOpenProject(p.id);
            }}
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
        hint="Click to open · drag out to share"
        selected={props.selectedIds.size}
        onClearSelection={props.onClearSelection}
        onDeleteSelection={props.onDeleteSelection}
      />
      <ul className="shot-sheet">
        {props.shots.map((p) => (
          <ScreenshotCard
            key={p.id}
            project={p}
            canReveal={canReveal}
            selected={props.selectedIds.has(p.id)}
            onPick={(e) => props.onPick(p.id, e)}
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

const VIEWS: Record<Space, Record<LibraryView, (p: LibraryContentProps) => ReactElement>> = {
  video: { grid: RecordingGrid, "no-matches": NoMatches, empty: EmptyLibrary },
  screenshot: { grid: ShotSheet, "no-matches": NoMatches, empty: EmptyLibrary },
};

export function LibraryContent(props: LibraryContentProps) {
  const visible = props.space === "video" ? props.recordings.length : props.shots.length;
  const View = VIEWS[props.space][libraryView(visible, props.query)];
  return (
    <div className="lib-main scroll-y">
      {!props.capabilities.bridge_connected && (
        <EngineOfflineCard checking={props.checkingEngine} onRetry={props.onRetryEngine} />
      )}
      {props.status.replay_active && (
        <ReplayStrip onSave={props.onSaveReplay} onStop={props.onStopReplay} />
      )}
      <ScopedContextMenu
        scope="library"
        keyScope="library"
        resolve={props.resolveMenu}
        onKeyDown={props.onLibraryKey}
      >
        <View {...props} />
      </ScopedContextMenu>
    </div>
  );
}
