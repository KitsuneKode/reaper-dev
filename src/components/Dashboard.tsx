import {
  type KeyboardEvent as ReactKeyboardEvent,
  lazy,
  type MouseEvent as ReactMouseEvent,
  type RefObject,
  Suspense,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { useRevealInFiles } from "../hooks/useRevealInFiles";
import { copyExportedFile } from "../lib/bridge";
import { errorText, isTyping } from "../lib/dom";
import { shortcutMayAct, stepOut } from "../lib/keyScope";
import {
  type ListSelection,
  NO_SELECTION,
  pick,
  pickAll,
  pickMods,
  picksInsteadOfOpening,
  prune,
  targetsOf,
} from "../lib/selection";
import { copyShotImage, copyShotText, isShotBusy } from "../lib/shotTasks";
import type { ReaperProject } from "../lib/types";
import { type LibraryCommands, libraryMenu } from "./dashboard/libraryMenu";
import { readRawPref, writeRawPref } from "../lib/prefs";
import { isSearchShortcut } from "../lib/shortcuts";
import { matchesQuery } from "../lib/shotActions";
import type { ScreenshotProject, VideoProject } from "../lib/types";
import { LibraryContent } from "./dashboard/LibraryContent";
import { LibraryHeader } from "./dashboard/LibraryHeader";
import { LibrarySidebar } from "./dashboard/LibrarySidebar";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Skeleton } from "@/components/ui/skeleton";
import type { DashboardProps, Space } from "./dashboard/types";

const RenameDialog = lazy(() =>
  import("./RenameDialog").then((mod) => ({ default: mod.RenameDialog })),
);
const SettingsWorkspace = lazy(() =>
  import("./settings/SettingsWorkspace").then((mod) => ({ default: mod.SettingsWorkspace })),
);

export type { DashboardProps } from "./dashboard/types";

const SPACE_KEY = "reaper:space";
const isSpace = (v: unknown): v is Space => v === "video" || v === "screenshot";

function useSearchShortcut(searchRef: RefObject<HTMLInputElement | null>, enabled: boolean) {
  useEffect(() => {
    if (!enabled) return;
    const onKey = (e: KeyboardEvent) => {
      if (!isSearchShortcut(e, false) || !shortcutMayAct(e)) return;
      e.preventDefault();
      searchRef.current?.focus();
      searchRef.current?.select();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [searchRef, enabled]);
}

function useLibraryLists(projects: DashboardProps["projects"], query: string) {
  return useMemo(() => {
    const recordings = projects.filter((p): p is VideoProject => p.kind === "video");
    const shots = projects.filter((p): p is ScreenshotProject => p.kind === "screenshot");
    return {
      totals: { video: recordings.length, screenshot: shots.length },
      recordings: recordings.filter((p) => matchesQuery(p, query)),
      shots: shots.filter((p) => matchesQuery(p, query)),
    };
  }, [projects, query]);
}

function cardOf(target: EventTarget | null): HTMLElement | null {
  return (target as HTMLElement | null)?.closest?.<HTMLElement>("[data-project-id]") ?? null;
}

/** The card's button in the library, or the project's row in the sidebar when no card shows. */
function focusCard(id: string): HTMLElement | null {
  const sel = `[data-project-id="${CSS.escape(id)}"]`;
  const card =
    document.querySelector<HTMLElement>(`[data-key-scope="library"] ${sel}`) ??
    document.querySelector<HTMLElement>(sel);
  return card?.querySelector<HTMLElement>("button, a[href]") ?? null;
}

function useLibraryCommands(
  props: DashboardProps,
  setSelection: (s: ListSelection) => void,
  setRenaming: (id: string | null) => void,
): LibraryCommands {
  const { onToast, onUpdateProject } = props;
  const reveal = useRevealInFiles((text) => onToast(text, { error: true })).reveal;
  return {
    open: props.onOpenProject,
    exportVideo: props.onExportProject,
    copy: (p) => {
      if (p.kind === "screenshot") void copyShotImage(p, onToast);
      else
        void copyExportedFile(p.video_path)
          .then(() => onToast("Copied the recording. Paste it in Files or a chat."))
          .catch((err) =>
            onToast(errorText(err, "Couldn’t copy the recording. Try again."), { error: true }),
          );
    },
    copyText: (p) => {
      if (p.kind === "screenshot") void copyShotText(p, onUpdateProject, onToast);
    },
    reveal: (path) => void reveal(path),
    rename: setRenaming,
    duplicate: props.onDuplicateProject,
    remove: (ids) => {
      setSelection(NO_SELECTION);
      props.onDeleteProjects(ids);
    },
    clearSelection: () => setSelection(NO_SELECTION),
    isBusy: isShotBusy,
  };
}

/** Library keys, which only act while focus is in the library. */
function libraryKeyCommand(
  e: ReactKeyboardEvent<HTMLElement>,
  ctx: {
    focused: ReaperProject | null;
    targets: () => string[];
    selection: ListSelection;
    order: readonly string[];
    cmd: LibraryCommands;
    setSelection: (s: ListSelection) => void;
  },
): boolean {
  const { focused, cmd } = ctx;
  const mod = e.ctrlKey || e.metaKey;
  if (isTyping(e.target) || e.altKey) return false;
  if (e.key === "Escape") {
    if (ctx.selection.ids.size > 0) {
      cmd.clearSelection();
      return true;
    }
    return stepOut(e.target);
  }
  if (mod && e.key.toLowerCase() === "a") {
    ctx.setSelection(pickAll(ctx.order));
    return true;
  }
  if (e.key === "Delete" || e.key === "Backspace") {
    const ids = focused ? ctx.targets() : [...ctx.selection.ids];
    if (ids.length === 0) return false;
    cmd.remove(ids);
    return true;
  }
  if (!focused || e.repeat) return false;
  if (e.key === "F2" && !mod) cmd.rename(focused.id);
  else if (mod && e.key.toLowerCase() === "d") cmd.duplicate(focused.id);
  else if (mod && e.key.toLowerCase() === "e" && focused.kind === "video")
    cmd.exportVideo(focused.id);
  else if (mod && e.key.toLowerCase() === "c" && e.shiftKey) cmd.copyText(focused);
  else if (mod && e.key.toLowerCase() === "c") cmd.copy(focused);
  else return false;
  return true;
}

export function Dashboard(props: DashboardProps) {
  const [space, setSpaceState] = useState<Space>(() => readRawPref(SPACE_KEY, isSpace, "video"));
  const [query, setQuery] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [selectionState, setSelection] = useState<ListSelection>(NO_SELECTION);
  const [renaming, setRenaming] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const lists = useLibraryLists(props.projects, query);
  const clearQuery = useCallback(() => setQuery(""), []);
  const visible: ReaperProject[] = space === "video" ? lists.recordings : lists.shots;
  const order = useMemo(() => visible.map((p) => p.id), [visible]);
  const selection = prune(selectionState, order);
  const cmd = useLibraryCommands(props, setSelection, setRenaming);
  const byId = (id: string) => props.projects.find((p) => p.id === id) ?? null;
  const renameTarget = renaming ? byId(renaming) : null;

  const setSpace = (next: Space) => {
    setSpaceState(next);
    setSettingsOpen(false);
    setSelection(NO_SELECTION);
  };

  useEffect(() => writeRawPref(SPACE_KEY, space), [space]);
  useSearchShortcut(searchRef, !settingsOpen);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key === "," && !isTyping(e.target)) {
        e.preventDefault();
        setSettingsOpen((open) => !open);
      } else if (e.key === "Escape" && settingsOpen && !isTyping(e.target)) {
        e.preventDefault();
        setSettingsOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [settingsOpen]);

  const onPick = (id: string, e: ReactMouseEvent) => {
    const mods = pickMods(e);
    if (!picksInsteadOfOpening(mods)) {
      if (selection.ids.size > 0) setSelection(NO_SELECTION);
      return false;
    }
    setSelection(pick(selection, id, order, mods));
    return true;
  };

  const resolveMenu = (target: Element) => {
    const id = cardOf(target)?.dataset.projectId;
    const p = id ? byId(id) : null;
    if (!id || !p) return null;
    if (!selection.ids.has(id) && selection.ids.size > 0) setSelection(NO_SELECTION);
    const targets = targetsOf(selection, id, order).flatMap((t) => byId(t) ?? []);
    return libraryMenu(p, targets, props.capabilities.bridge_connected, cmd);
  };

  const onLibraryKey = (e: ReactKeyboardEvent<HTMLElement>) => {
    const id = cardOf(e.target)?.dataset.projectId ?? null;
    const handled = libraryKeyCommand(e, {
      focused: id ? byId(id) : null,
      targets: () => (id ? targetsOf(selection, id, order) : []),
      selection,
      order,
      cmd,
      setSelection,
    });
    if (handled) {
      e.preventDefault();
      e.stopPropagation();
    }
  };

  return (
    <SidebarProvider className="lib">
      <LibrarySidebar
        {...props}
        space={space}
        settingsOpen={settingsOpen}
        onSpaceChange={setSpace}
        counts={lists.totals}
        onOpenSettings={() => setSettingsOpen(true)}
        commands={cmd}
      />
      <SidebarInset className="lib-inset">
        {settingsOpen ? (
          <Suspense fallback={<Skeleton className="flex-1" aria-busy="true" />}>
            <SettingsWorkspace
              {...props}
              space={space}
              onSpaceChange={setSpaceState}
              onClose={() => setSettingsOpen(false)}
            />
          </Suspense>
        ) : (
          <>
            <LibraryHeader
              {...props}
              space={space}
              query={query}
              onQueryChange={setQuery}
              searchRef={searchRef}
            />
            <LibraryContent
              {...props}
              space={space}
              query={query}
              onClearQuery={clearQuery}
              recordings={lists.recordings}
              shots={lists.shots}
              totals={lists.totals}
              selectedIds={selection.ids}
              onPick={onPick}
              resolveMenu={resolveMenu}
              onLibraryKey={onLibraryKey}
              onClearSelection={cmd.clearSelection}
              onDeleteSelection={() => cmd.remove(order.filter((o) => selection.ids.has(o)))}
            />
          </>
        )}
      </SidebarInset>
      {renameTarget && (
        <Suspense fallback={null}>
          <RenameDialog
            target={{ id: renameTarget.id, title: renameTarget.title || "Untitled" }}
            onRename={props.onRenameProject}
            onClose={() => setRenaming(null)}
            returnFocus={() => (renaming ? focusCard(renaming) : null)}
          />
        </Suspense>
      )}
    </SidebarProvider>
  );
}
