import { Copy, ScanText, SquarePen, Trash2 } from "lucide-react";
import { AnimatePresence, m } from "motion/react";
import { type DragEvent, useState } from "react";
import { Spinner } from "@/components/ui/spinner";
import { useFlash } from "../../hooks/useFlash";
import { SPRING_SNAPPY } from "../../lib/motionTokens";
import { shotGeometry } from "../../editor/annotations";
import { mediaUrl } from "../../lib/bridge";
import { errorText } from "../../lib/dom";
import { revealPathOf } from "../../lib/files";
import { isSampleProject } from "../../lib/presets";
import { copyScreenshot, ocrScreenshot, shotFilePath } from "../../lib/shotActions";
import { relativeTime } from "../../lib/time";
import type { ReaperProject, ScreenshotProject } from "../../lib/types";
import { Hint } from "../hint";
import { ProjectThumb } from "../ProjectThumb";
import { IconAction, RevealAction } from "./LibraryParts";
import { fileUrlFor } from "./model";
import type { ToastFn } from "./types";

type ShotBusy = "copy" | "ocr" | null;

interface ScreenshotCardProps {
  project: ScreenshotProject;
  canReveal: boolean;
  onOpen: () => void;
  onDelete: () => void;
  onUpdate: (p: ReaperProject) => void;
  onToast: ToastFn;
}

const FLASH_LABEL: Record<"copy" | "ocr" | "done", string> = {
  copy: "Copying",
  ocr: "Reading text",
  done: "Copied",
};

function startFileDrag(e: DragEvent<HTMLButtonElement>, filePath: string | null) {
  if (!filePath) {
    e.preventDefault();
    return;
  }
  const name = filePath.split("/").pop() || "screenshot.png";
  e.dataTransfer.effectAllowed = "copy";
  e.dataTransfer.setData("text/uri-list", fileUrlFor(filePath));
  e.dataTransfer.setData("text/plain", filePath);
  const http = mediaUrl(filePath);
  if (http)
    e.dataTransfer.setData(
      "DownloadURL",
      `image/png:${name}:${new URL(http, window.location.href).href}`,
    );
}

function useShotCardActions(
  project: ScreenshotProject,
  onUpdate: ScreenshotCardProps["onUpdate"],
  onToast: ToastFn,
) {
  const [busy, setBusy] = useState<ShotBusy>(null);
  const copied = useFlash<true>();

  const copy = async () => {
    if (busy) return;
    setBusy("copy");
    try {
      const res = await copyScreenshot(project);
      if (!res.copied) throw new Error("Clipboard unavailable");
      copied.show(true, 1400);
      onToast("Copied to clipboard");
    } catch (err) {
      onToast(errorText(err, "Couldn’t copy"), { error: true });
    } finally {
      setBusy(null);
    }
  };

  const ocr = async () => {
    if (busy) return;
    if (!project.image_path) {
      onToast("Text recognition runs on captured screenshots", { error: true });
      return;
    }
    setBusy("ocr");
    try {
      const res = await ocrScreenshot(project);
      if (!res.text) {
        onToast("No text found in this shot");
        return;
      }
      if (res.text !== project.ocr_text) onUpdate({ ...project, ocr_text: res.text });
      onToast(`Copied ${res.text.length.toLocaleString()} characters of text`);
    } catch (err) {
      onToast(errorText(err, "Text recognition failed"), { error: true });
    } finally {
      setBusy(null);
    }
  };

  return { busy, copied: copied.value === true, copy, ocr };
}

function ShotFlash({ busy, copied }: { busy: ShotBusy; copied: boolean }) {
  const state = busy ?? (copied ? "done" : null);
  return (
    <AnimatePresence>
      {state && (
        <m.span
          className="shot-flash"
          initial={{ opacity: 0, scale: 0.96 }}
          animate={{ opacity: 1, scale: 1 }}
          exit={{ opacity: 0, transition: { duration: 0.16 } }}
          transition={SPRING_SNAPPY}
        >
          {busy ? <Spinner /> : <Copy strokeWidth={2} />}
          {FLASH_LABEL[state]}
        </m.span>
      )}
    </AnimatePresence>
  );
}

export function ScreenshotCard({
  project,
  canReveal,
  onOpen,
  onDelete,
  onUpdate,
  onToast,
}: ScreenshotCardProps) {
  const { busy, copied, copy, ocr } = useShotCardActions(project, onUpdate, onToast);
  const geo = shotGeometry(project);
  const sample = isSampleProject(project);
  const filePath = shotFilePath(project);
  const revealPath = canReveal ? revealPathOf(project) : null;
  const title = project.title || "Untitled";

  return (
    <li className="shot-card">
      <Hint label="Click to copy · double-click to edit">
        <button
          type="button"
          className="shot-frame"
          style={{ aspectRatio: `${geo.outW} / ${geo.outH}` }}
          aria-label={`Copy ${project.title || "screenshot"} to the clipboard`}
          aria-busy={busy !== null}
          draggable={Boolean(filePath)}
          onDragStart={(e) => startFileDrag(e, filePath)}
          onClick={() => void copy()}
          onDoubleClick={onOpen}
        >
          <ProjectThumb project={project} />
          <ShotFlash busy={busy} copied={copied} />
        </button>
      </Hint>
      <div className="card-meta">
        <Hint label={title}>
          <button type="button" className="card-title" onClick={onOpen}>
            {title}
          </button>
        </Hint>
        <span className="card-sub tnum">
          {sample ? "Sample · " : ""}
          <span className="mono">
            {project.width}×{project.height}
          </span>
          {" · "}
          {relativeTime(project.created_at)}
          {project.ocr_text ? " · text" : ""}
        </span>
      </div>
      <div className="card-actions">
        <IconAction label="Open in editor" onClick={onOpen}>
          <SquarePen strokeWidth={1.75} />
        </IconAction>
        <IconAction label="Copy" onClick={() => void copy()} disabled={busy !== null}>
          <Copy strokeWidth={1.75} />
        </IconAction>
        <IconAction
          label="Copy text (OCR)"
          onClick={() => void ocr()}
          disabled={sample || busy !== null}
        >
          <ScanText strokeWidth={1.75} />
        </IconAction>
        {revealPath && <RevealAction path={revealPath} onToast={onToast} />}
        <IconAction label="Delete" danger onClick={onDelete}>
          <Trash2 strokeWidth={1.75} />
        </IconAction>
      </div>
    </li>
  );
}
