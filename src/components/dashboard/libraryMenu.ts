import {
  Copy,
  CopyPlus,
  FolderOpen,
  PenLine,
  ScanText,
  SquarePen,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { revealPathOf } from "../../lib/files";
import { KEY, type MenuAction, type MenuSpec } from "../../lib/menuModel";
import { isSampleProject } from "../../lib/presets";
import { plural } from "../../lib/time";
import type { ReaperProject } from "../../lib/types";

/** What the library can do to its projects, from a menu, a key or a card button. */
export interface LibraryCommands {
  open: (id: string) => void;
  exportVideo: (id: string) => void;
  copy: (p: ReaperProject) => void;
  copyText: (p: ReaperProject) => void;
  reveal: (path: string) => void;
  rename: (id: string) => void;
  duplicate: (id: string) => void;
  remove: (ids: readonly string[]) => void;
  clearSelection: () => void;
  isBusy: (id: string) => boolean;
}

function nounOf(targets: readonly ReaperProject[]): string {
  const videos = targets.filter((t) => t.kind === "video").length;
  if (videos === targets.length) return "recording";
  return videos === 0 ? "screenshot" : "item";
}

function manyMenu(targets: readonly ReaperProject[], cmd: LibraryCommands): MenuSpec {
  const ids = targets.map((t) => t.id);
  const videos = targets.filter((t) => t.kind === "video" && !isSampleProject(t));
  const label = plural(targets.length, nounOf(targets));
  return {
    title: `${label} selected`,
    items: [
      {
        id: "export-all",
        label: `Export ${plural(videos.length, "recording")}`,
        icon: Upload,
        hidden: videos.length === 0,
        onSelect: () => {
          for (const v of videos) cmd.exportVideo(v.id);
        },
      },
      {
        id: "clear",
        label: "Clear selection",
        icon: X,
        keys: [KEY.esc],
        onSelect: cmd.clearSelection,
      },
      {
        id: "delete",
        label: `Delete ${label}`,
        icon: Trash2,
        keys: [KEY.del],
        destructive: true,
        onSelect: () => cmd.remove(ids),
      },
    ],
  };
}

function oneMenu(p: ReaperProject, canReveal: boolean, cmd: LibraryCommands): MenuSpec {
  const sample = isSampleProject(p);
  const shot = p.kind === "screenshot";
  const busy = cmd.isBusy(p.id);
  const revealPath = canReveal ? revealPathOf(p) : null;
  const items: MenuAction[] = [
    {
      id: "open",
      group: "open",
      label: shot ? "Annotate" : "Open in editor",
      icon: SquarePen,
      keys: [KEY.enter],
      onSelect: () => cmd.open(p.id),
    },
    {
      id: "export",
      group: "open",
      label: "Export",
      icon: Upload,
      keys: [KEY.mod, "E"],
      hidden: shot,
      disabled: sample,
      onSelect: () => cmd.exportVideo(p.id),
    },
    {
      id: "copy",
      group: "copy",
      label: shot ? "Copy image" : "Copy file",
      icon: Copy,
      keys: [KEY.mod, "C"],
      disabled: busy || (!shot && (sample || !canReveal)),
      onSelect: () => cmd.copy(p),
    },
    {
      id: "copy-text",
      group: "copy",
      label: "Copy text",
      icon: ScanText,
      keys: [KEY.mod, KEY.shift, "C"],
      hidden: !shot,
      disabled: sample || busy,
      onSelect: () => cmd.copyText(p),
    },
    {
      id: "reveal",
      group: "file",
      label: "Reveal in Files",
      icon: FolderOpen,
      disabled: !revealPath,
      onSelect: () => revealPath && cmd.reveal(revealPath),
    },
    {
      id: "rename",
      group: "file",
      label: "Rename…",
      icon: PenLine,
      keys: [KEY.f2],
      onSelect: () => cmd.rename(p.id),
    },
    {
      id: "duplicate",
      group: "file",
      label: "Duplicate",
      icon: CopyPlus,
      keys: [KEY.mod, "D"],
      disabled: sample,
      onSelect: () => cmd.duplicate(p.id),
    },
    {
      id: "delete",
      label: "Delete",
      icon: Trash2,
      keys: [KEY.del],
      destructive: true,
      onSelect: () => cmd.remove([p.id]),
    },
  ];
  return { title: p.title || "Untitled", items };
}

/** The menu for a right-click on `p`, which acts on every target (the selection, or `p`). */
export function libraryMenu(
  p: ReaperProject,
  targets: readonly ReaperProject[],
  canReveal: boolean,
  cmd: LibraryCommands,
): MenuSpec {
  return targets.length > 1 ? manyMenu(targets, cmd) : oneMenu(p, canReveal, cmd);
}
