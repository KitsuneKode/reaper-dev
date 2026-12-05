import { Copy, Download, EyeOff, Maximize, Pause, Play, ZoomIn } from "lucide-react";
import { exportPngBlob } from "../../lib/bridge";
import { errorText } from "../../lib/dom";
import { KEY, type MenuSpec } from "../../lib/menuModel";
import { safeFileName } from "../../lib/shotActions";
import { formatTimecode } from "../../lib/spring";
import type { EditorNote } from "../../hooks/useEditorNote";

/** The preview as it stands, as a PNG. */
export function canvasPng(canvas: HTMLCanvasElement): Promise<Blob> {
  return new Promise((resolve, reject) => {
    try {
      canvas.toBlob((blob) => {
        if (blob) resolve(blob);
        else reject(new Error("Couldn’t read the frame. Try again."));
      }, "image/png");
    } catch (err) {
      reject(new Error("Couldn’t read the frame. Try again.", { cause: err }));
    }
  });
}

export function frameFileName(title: string, id: string, atMs: number): string {
  const time = formatTimecode(atMs)
    .replaceAll(/[^\d]+/g, "-")
    .replace(/-+$/, "");
  return `${safeFileName(title, id)}-${time}.png`;
}

/** Copies or saves the frame on the stage; says what happened in a note. */
export async function exportFrame(
  canvas: HTMLCanvasElement | null,
  name: string,
  copy: boolean,
  note: (n: EditorNote) => void,
): Promise<void> {
  if (!canvas) return;
  try {
    const res = await exportPngBlob(await canvasPng(canvas), name, copy);
    if (copy)
      note({
        text: res.copied ? "Copied the frame" : "Couldn’t copy the frame. Try again.",
        error: !res.copied,
      });
    else note({ text: "Saved the frame", revealPath: res.path ?? null });
  } catch (err) {
    note({
      text: errorText(
        err,
        copy ? "Couldn’t copy the frame. Try again." : "Couldn’t save the frame. Try again.",
      ),
      error: true,
    });
  }
}

export interface StageMenuActions {
  playing: boolean;
  atMs: number;
  togglePlay: () => void;
  copyFrame: () => void;
  saveFrame: () => void;
  toggleFullscreen: () => void;
  addZoom: () => void;
  addMark: () => void;
}

export function stageMenu(a: StageMenuActions): MenuSpec {
  return {
    title: `Frame at ${formatTimecode(a.atMs)}`,
    items: [
      {
        id: "play",
        group: "play",
        label: a.playing ? "Pause" : "Play",
        icon: a.playing ? Pause : Play,
        keys: [KEY.space],
        onSelect: a.togglePlay,
      },
      {
        id: "fullscreen",
        group: "play",
        label: "Full screen",
        icon: Maximize,
        keys: ["F"],
        onSelect: a.toggleFullscreen,
      },
      { id: "copy", group: "frame", label: "Copy frame", icon: Copy, onSelect: a.copyFrame },
      {
        id: "save",
        group: "frame",
        label: "Save frame as PNG",
        icon: Download,
        onSelect: a.saveFrame,
      },
      {
        id: "zoom",
        group: "add",
        label: "Add a zoom here",
        icon: ZoomIn,
        keys: ["Z"],
        onSelect: a.addZoom,
      },
      {
        id: "mark",
        group: "add",
        label: "Hide a region here",
        icon: EyeOff,
        keys: ["H"],
        onSelect: a.addMark,
      },
    ],
  };
}
