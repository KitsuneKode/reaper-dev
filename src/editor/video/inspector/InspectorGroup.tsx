import type { ReactNode } from "react";
import { cn } from "@/lib/utils";
import type { VideoMask, VideoMaskKind, VideoProject } from "../../../lib/types";
import type { SocialPreset } from "../constants";
import type { SafeAreaPlatform } from "../SafeAreaOverlay";
import type { LiveCamera } from "../useLiveCamera";
import type { VideoEdits } from "../useVideoEdits";
import type { VideoPlayer } from "../useVideoPlayer";
import type { VideoTasks } from "../useVideoTasks";
import type { ZoomSelection } from "../useZoomSelection";
import type { VideoView } from "../view";

export interface InspectorContext {
  project: VideoProject;
  view: VideoView;
  edits: VideoEdits;
  selection: ZoomSelection;
  player: VideoPlayer;
  camera: LiveCamera;
  tasks: VideoTasks;
  frames: string[];
  social: SocialPreset | null;
  onSocialPreset: (preset: SocialPreset) => void;
  playheadMs: number;
  rawAudioBypass: boolean;
  onToggleRawAudioBypass: (next: boolean) => void;
  selectedMaskId: string | null;
  onSelectMask: (id: string | null) => void;
  onAddMask: (kind: VideoMaskKind) => void;
  onChangeMask: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask: (id: string) => void;
  safeArea: SafeAreaPlatform;
  onChangeSafeArea: (next: SafeAreaPlatform) => void;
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
