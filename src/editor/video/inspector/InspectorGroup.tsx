import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import type { VideoProject } from "../../../lib/types";
import type { FormatPreset } from "../constants";
import type { VideoView } from "../view";
import type { LiveCamera } from "../useLiveCamera";
import type { MarkEdits } from "../useMarkEdits";
import type { VideoEdits } from "../useVideoEdits";
import type { VideoPlayer } from "../useVideoPlayer";
import type { VideoTasks } from "../useVideoTasks";
import type { ZoomSelection } from "../useZoomSelection";
import type { FilmSprite } from "../media";

export interface InspectorContext {
  project: VideoProject;
  view: VideoView;
  edits: VideoEdits;
  marks: MarkEdits;
  selection: ZoomSelection;
  player: VideoPlayer;
  camera: LiveCamera;
  tasks: VideoTasks;
  filmstrip: FilmSprite | null;
  peaks: number[] | null;
  format: FormatPreset | null;
  onFormat: (format: FormatPreset) => void;
  safeArea: boolean;
  onSafeArea: (visible: boolean) => void;
  monitor: MixMonitor;
}

/** Whether a mastered mix exists and whether the preview plays it or the raw recording. */
export interface MixMonitor {
  mastered: boolean;
  raw: boolean;
  setRaw: (raw: boolean) => void;
}

export function InspectorGroup({
  title,
  aside,
  children,
  disabled,
}: {
  title: string;
  aside?: ReactNode;
  children: ReactNode;
  disabled?: boolean;
}) {
  return (
    <section
      className={cn("insp-group", disabled && "is-off")}
      aria-label={title}
      data-disabled={disabled ? "true" : undefined}
    >
      <div className="insp-head">
        <h3>{title}</h3>
        {aside}
      </div>
      <div className="insp-body">{children}</div>
    </section>
  );
}

export function InspNum({ children, strong }: { children: ReactNode; strong?: boolean }) {
  return <span className={cn("insp-num", strong && "ink-1")}>{children}</span>;
}
