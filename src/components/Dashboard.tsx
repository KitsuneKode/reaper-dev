import { type RefObject, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { deleteExportFile, type ExportedFileEntry, listExports } from "../lib/bridge";
import { isTyping } from "../lib/dom";
import { readRawPref, writeRawPref } from "../lib/prefs";
import { isSearchShortcut } from "../lib/shortcuts";
import { matchesQuery } from "../lib/shotActions";
import type { ScreenshotProject, VideoProject } from "../lib/types";
import { LibraryContent } from "./dashboard/LibraryContent";
import { LibraryHeader } from "./dashboard/LibraryHeader";
import { SettingsSheet } from "./dashboard/SettingsSheet";
import type { DashboardProps, Space } from "./dashboard/types";

export type { DashboardProps } from "./dashboard/types";

const SPACE_KEY = "reaper:space";
const isSpace = (v: unknown): v is Space => v === "video" || v === "screenshot" || v === "exports";

function useSearchShortcut(searchRef: RefObject<HTMLInputElement | null>, enabled: boolean) {
  useEffect(() => {
    if (!enabled) return;
    const onKey = (e: KeyboardEvent) => {
      if (!isSearchShortcut(e, isTyping(e.target))) return;
      e.preventDefault();
      searchRef.current?.focus();
      searchRef.current?.select();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [searchRef, enabled]);
}

function useLibraryLists(
  projects: DashboardProps["projects"],
  exportFiles: ExportedFileEntry[],
  query: string,
) {
  return useMemo(() => {
    const recordings = projects.filter((p): p is VideoProject => p.kind === "video");
    const shots = projects.filter((p): p is ScreenshotProject => p.kind === "screenshot");
    const q = query.trim().toLowerCase();
    const filteredExports = q
      ? exportFiles.filter((f) => f.name.toLowerCase().includes(q))
      : exportFiles;
    return {
      totals: {
        video: recordings.length,
        screenshot: shots.length,
        exports: exportFiles.length,
      },
      recordings: recordings.filter((p) => matchesQuery(p, query)),
      shots: shots.filter((p) => matchesQuery(p, query)),
      exportFiles: filteredExports,
    };
  }, [projects, exportFiles, query]);
}

export function Dashboard(props: DashboardProps) {
  const [space, setSpace] = useState<Space>(() => readRawPref(SPACE_KEY, isSpace, "video"));
  const [query, setQuery] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [exportFiles, setExportFiles] = useState<ExportedFileEntry[]>([]);
  const [exportsDir, setExportsDir] = useState("~/Videos/Reaper");
  const searchRef = useRef<HTMLInputElement>(null);
  const { onToast } = props;

  const refreshExports = useCallback(() => {
    if (!props.capabilities.bridge_connected) return;
    void listExports()
      .then((res) => {
        setExportFiles(res.files);
        if (res.dir) setExportsDir(res.dir);
      })
      .catch(() => undefined);
  }, [props.capabilities.bridge_connected]);

  const { lastExportPath } = props;
  useEffect(() => {
    if (space === "exports" || lastExportPath !== null || props.capabilities.bridge_connected) {
      refreshExports();
    }
  }, [refreshExports, lastExportPath, space, props.capabilities.bridge_connected]);

  const handleDeleteExport = useCallback(
    (name: string) => {
      void deleteExportFile(name)
        .then(() => {
          setExportFiles((cur) => cur.filter((f) => f.name !== name));
          onToast(`Deleted ${name}`);
        })
        .catch((err) =>
          onToast(err instanceof Error ? err.message : "Couldn't delete export", { error: true }),
        );
    },
    [onToast],
  );

  const lists = useLibraryLists(props.projects, exportFiles, query);
  const clearQuery = useCallback(() => setQuery(""), []);

  useEffect(() => writeRawPref(SPACE_KEY, space), [space]);
  useSearchShortcut(searchRef, !settingsOpen);

  return (
    <div className="lib">
      <LibraryHeader
        {...props}
        space={space}
        onSpaceChange={setSpace}
        counts={lists.totals}
        query={query}
        onQueryChange={setQuery}
        searchRef={searchRef}
        onOpenSettings={() => setSettingsOpen(true)}
      />
      <LibraryContent
        {...props}
        space={space}
        query={query}
        onClearQuery={clearQuery}
        recordings={lists.recordings}
        shots={lists.shots}
        exportFiles={lists.exportFiles}
        exportsDir={exportsDir}
        onRefreshExports={refreshExports}
        onDeleteExport={handleDeleteExport}
        totals={lists.totals}
      />
      <SettingsSheet {...props} open={settingsOpen} onOpenChange={setSettingsOpen} />
    </div>
  );
}
