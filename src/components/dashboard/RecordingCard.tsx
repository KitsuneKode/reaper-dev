import { SquarePen, Trash2, Upload } from "lucide-react";
import { type MouseEvent, type PointerEvent, useEffect, useRef, useState } from "react";
import { revealPathOf } from "../../lib/files";
import { isSampleProject } from "../../lib/presets";
import { formatDuration } from "../../lib/spring";
import type { VideoProject } from "../../lib/types";
import { Hint } from "../hint";
import { ProjectThumb } from "../ProjectThumb";
import { IconAction, RevealAction } from "./LibraryParts";
import { recordingMeta } from "./model";
import type { ToastFn } from "./types";

interface RecordingCardProps {
  project: VideoProject;
  canReveal: boolean;
  selected: boolean;
  onOpen: () => void;
  /** Selects on a Ctrl or Shift click and says so; a plain click opens instead. */
  onPick: (e: MouseEvent) => boolean;
  onExport: () => void;
  onDelete: () => void;
  onToast: ToastFn;
}

function usePosterScrub() {
  const [scrub, setScrub] = useState<number | null>(null);
  const rafRef = useRef(0);
  const nextRef = useRef<number | null>(null);

  useEffect(() => () => cancelAnimationFrame(rafRef.current), []);

  const onPointerMove = (e: PointerEvent<HTMLButtonElement>) => {
    if (e.pointerType !== "mouse") return;
    const r = e.currentTarget.getBoundingClientRect();
    nextRef.current = Math.max(0, Math.min(1, (e.clientX - r.left) / Math.max(1, r.width)));
    if (rafRef.current) return;
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = 0;
      setScrub(nextRef.current);
    });
  };

  const onPointerLeave = () => {
    cancelAnimationFrame(rafRef.current);
    rafRef.current = 0;
    nextRef.current = null;
    setScrub(null);
  };

  return { scrub, onPointerMove, onPointerLeave };
}

export function RecordingCard({
  project,
  canReveal,
  selected,
  onOpen,
  onPick,
  onExport,
  onDelete,
  onToast,
}: RecordingCardProps) {
  const { scrub, onPointerMove, onPointerLeave } = usePosterScrub();
  const sample = isSampleProject(project);
  const revealPath = canReveal ? revealPathOf(project) : null;
  const title = project.title || "Untitled";
  const activate = (e: MouseEvent) => {
    if (!onPick(e)) onOpen();
  };

  return (
    <li
      className="rec-card select-none"
      data-project-id={project.id}
      data-selected={selected ? "true" : undefined}
    >
      <button
        type="button"
        className="rec-poster"
        aria-label={`Open ${title}${selected ? ", selected" : ""}`}
        onClick={activate}
        onPointerMove={onPointerMove}
        onPointerLeave={onPointerLeave}
      >
        <ProjectThumb project={project} scrub={scrub} />
        <span className="poster-pill tnum">{formatDuration(project.duration_ms)}</span>
        <span className="poster-pill is-right mono tnum">
          {project.width}×{project.height}
        </span>
        <span
          className="poster-scrub"
          style={{ transform: `scaleX(${scrub ?? 0})`, opacity: scrub === null ? 0 : 1 }}
          aria-hidden="true"
        />
      </button>
      <div className="card-meta">
        <Hint label={title}>
          <button type="button" className="card-title" onClick={activate}>
            {title}
          </button>
        </Hint>
        <span className="card-sub tnum">{recordingMeta(project, sample)}</span>
      </div>
      <div className="card-actions">
        <IconAction label="Open in editor" onClick={onOpen}>
          <SquarePen strokeWidth={1.75} />
        </IconAction>
        <IconAction label="Export" onClick={onExport} disabled={sample}>
          <Upload strokeWidth={1.75} />
        </IconAction>
        {revealPath && <RevealAction path={revealPath} onToast={onToast} />}
        <IconAction label="Delete" danger onClick={onDelete}>
          <Trash2 strokeWidth={1.75} />
        </IconAction>
      </div>
    </li>
  );
}
