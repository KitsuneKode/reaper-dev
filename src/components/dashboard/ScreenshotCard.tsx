import { Copy, ScanText, SquarePen, Trash2 } from "lucide-react";
import { AnimatePresence, m } from "motion/react";
import type { DragEvent, MouseEvent } from "react";
import { Spinner } from "@/components/ui/spinner";
import { SPRING_SNAPPY } from "../../lib/motionTokens";
import { shotGeometry } from "../../editor/annotations";
import { mediaUrl } from "../../lib/bridge";
import { revealPathOf } from "../../lib/files";
import { isSampleProject } from "../../lib/presets";
import { shotFilePath } from "../../lib/shotActions";
import { copyShotImage, copyShotText, type ShotTaskState, useShotTask } from "../../lib/shotTasks";
import { relativeTime } from "../../lib/time";
import type { ReaperProject, ScreenshotProject } from "../../lib/types";
import { Hint } from "../hint";
import { ProjectThumb } from "../ProjectThumb";
import { IconAction, RevealAction } from "./LibraryParts";
import { fileUrlFor } from "./model";
import type { ToastFn } from "./types";

interface ScreenshotCardProps {
  project: ScreenshotProject;
  canReveal: boolean;
  selected: boolean;
  onOpen: () => void;
  /** Selects on a Ctrl or Shift click and says so; a plain click opens instead. */
  onPick: (e: MouseEvent) => boolean;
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

function ShotFlash({ state }: { state: ShotTaskState }) {
  const busy = state === "copy" || state === "ocr";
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
          {busy ? <Spinner /> : <Copy strokeWidth={1.75} />}
          {FLASH_LABEL[state]}
        </m.span>
      )}
    </AnimatePresence>
  );
}

export function ScreenshotCard({
  project,
  canReveal,
  selected,
  onOpen,
  onPick,
  onDelete,
  onUpdate,
  onToast,
}: ScreenshotCardProps) {
  const task = useShotTask(project.id);
  const busy = task === "copy" || task === "ocr";
  const copy = () => copyShotImage(project, onToast);
  const ocr = () => copyShotText(project, onUpdate, onToast);
  const activate = (e: MouseEvent) => {
    if (!onPick(e)) onOpen();
  };
  const geo = shotGeometry(project);
  const sample = isSampleProject(project);
  const filePath = shotFilePath(project);
  const revealPath = canReveal ? revealPathOf(project) : null;
  const title = project.title || "Untitled";

  return (
    <li
      className="shot-card select-none"
      data-project-id={project.id}
      data-selected={selected ? "true" : undefined}
    >
      <Hint label="Open screenshot">
        <button
          type="button"
          className="shot-frame"
          style={{ aspectRatio: `${geo.outW} / ${geo.outH}` }}
          aria-label={`Open ${title}${selected ? ", selected" : ""}`}
          aria-busy={busy}
          draggable={Boolean(filePath)}
          onDragStart={(e) => startFileDrag(e, filePath)}
          onClick={activate}
        >
          <ProjectThumb project={project} />
          <ShotFlash state={task} />
        </button>
      </Hint>
      <div className="card-meta">
        <Hint label={title}>
          <button type="button" className="card-title" onClick={activate}>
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
        <IconAction label="Copy image" onClick={() => void copy()} disabled={busy}>
          <Copy strokeWidth={1.75} />
        </IconAction>
        <IconAction label="Copy text (OCR)" onClick={() => void ocr()} disabled={sample || busy}>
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
