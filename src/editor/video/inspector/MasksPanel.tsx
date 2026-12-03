import { EyeOff, Minus, Plus, Sparkles, Trash2 } from "lucide-react";
import { memo } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { SegmentedControl } from "../../../components/fields";
import { formatTimecode } from "../../../lib/spring";
import type { VideoMask, VideoMaskKind, VideoMaskStyle } from "../../../lib/types";
import { nudgeMaskTiming } from "../timelineOverview";
import { InspectorGroup, InspNum } from "./InspectorGroup";

export interface MasksPanelProps {
  masks: VideoMask[];
  selectedMaskId: string | null;
  playheadMs: number;
  durationMs: number;
  onSelect: (id: string | null) => void;
  onAddMask: (kind: VideoMaskKind) => void;
  onChangeMask: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask: (id: string) => void;
  onSeek: (ms: number) => void;
}

const KIND_OPTIONS: readonly { value: VideoMaskKind; label: string }[] = [
  { value: "mask", label: "Mask" },
  { value: "highlight", label: "Spotlight" },
];

const STYLE_OPTIONS: readonly { value: VideoMaskStyle; label: string }[] = [
  { value: "blur", label: "Blur" },
  { value: "pixelate", label: "Pixelate" },
  { value: "solid", label: "Solid" },
];

const STYLE_LABEL: Record<VideoMaskStyle, string> = {
  blur: "Blur",
  pixelate: "Pixelate",
  solid: "Solid",
};

const TIMING_STEP_MS = 500;

function MaskListItem({
  mask,
  selected,
  activeAtPlayhead,
  onSelectAndSeek,
  onDelete,
}: {
  mask: VideoMask;
  selected: boolean;
  activeAtPlayhead: boolean;
  onSelectAndSeek: (mask: VideoMask) => void;
  onDelete: (id: string) => void;
}) {
  const isHighlight = mask.kind === "highlight";

  return (
    <li className="flex items-center gap-1">
      <button
        type="button"
        className="insp-list-row flex-1"
        aria-pressed={selected}
        onClick={() => onSelectAndSeek(mask)}
      >
        <span
          className={cn(
            "size-1.5 shrink-0 rounded-full",
            isHighlight ? "bg-primary" : "bg-danger",
            activeAtPlayhead && "ring-2 ring-ink-1/40",
          )}
          aria-hidden="true"
        />
        <span className="min-w-0 flex-1 truncate">
          {isHighlight ? "Spotlight" : "Mask"}
          <span className="ink-3"> · {STYLE_LABEL[mask.style]}</span>
        </span>
        <span className="mono tnum shrink-0 text-2xs text-ink-3">
          {formatTimecode(mask.start_ms)} – {formatTimecode(mask.end_ms)}
        </span>
      </button>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label={`Delete ${isHighlight ? "spotlight" : "privacy mask"}`}
        onClick={() => onDelete(mask.id)}
      >
        <Trash2 strokeWidth={1.75} />
      </Button>
    </li>
  );
}

function TimingNudgeRow({
  label,
  valueMs,
  onStep,
  onSnapToPlayhead,
}: {
  label: string;
  valueMs: number;
  onStep: (deltaMs: number) => void;
  onSnapToPlayhead: () => void;
}) {
  return (
    <div className="flex items-center justify-between gap-2">
      <span className="text-xs text-ink-2">{label}</span>
      <div className="flex items-center gap-1">
        <Button
          variant="secondary"
          size="icon-xs"
          aria-label={`Move ${label.toLowerCase()} earlier by 0.5s`}
          onClick={() => onStep(-TIMING_STEP_MS)}
        >
          <Minus strokeWidth={2} />
        </Button>
        <Button
          variant="ghost"
          size="xs"
          aria-label={`Set ${label.toLowerCase()} to playhead`}
          onClick={onSnapToPlayhead}
        >
          <span className="mono tnum">{formatTimecode(valueMs)}</span>
        </Button>
        <Button
          variant="secondary"
          size="icon-xs"
          aria-label={`Move ${label.toLowerCase()} later by 0.5s`}
          onClick={() => onStep(TIMING_STEP_MS)}
        >
          <Plus strokeWidth={2} />
        </Button>
      </div>
    </div>
  );
}

function SelectedMaskEditor({
  mask,
  playheadMs,
  durationMs,
  onChangeMask,
  onDeleteMask,
}: {
  mask: VideoMask;
  playheadMs: number;
  durationMs: number;
  onChangeMask: (id: string, patch: Partial<VideoMask>) => void;
  onDeleteMask: (id: string) => void;
}) {
  const durSec = ((mask.end_ms - mask.start_ms) / 1000).toFixed(1);

  const applyTiming = (field: "start_ms" | "end_ms", deltaMs: number) => {
    onChangeMask(mask.id, nudgeMaskTiming(mask, field, deltaMs, durationMs));
  };

  return (
    <div className="flex flex-col gap-2.5 rounded-lg border border-line bg-well/60 p-2.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-2xs font-medium text-ink-2">Selected overlay</span>
        <span className="mono tnum text-2xs text-ink-3">{durSec}s</span>
      </div>
      <SegmentedControl<VideoMaskKind>
        label="Overlay kind"
        full
        size="sm"
        value={mask.kind}
        onChange={(kind) =>
          onChangeMask(mask.id, { kind, opacity: kind === "highlight" ? 0.65 : 1 })
        }
        options={KIND_OPTIONS}
      />
      <SegmentedControl<VideoMaskStyle>
        label="Mask style"
        full
        size="sm"
        value={mask.style}
        onChange={(style) => onChangeMask(mask.id, { style })}
        options={STYLE_OPTIONS}
      />
      <div className="flex flex-col gap-1.5">
        <TimingNudgeRow
          label="Start"
          valueMs={mask.start_ms}
          onStep={(delta) => applyTiming("start_ms", delta)}
          onSnapToPlayhead={() => applyTiming("start_ms", playheadMs - mask.start_ms)}
        />
        <TimingNudgeRow
          label="End"
          valueMs={mask.end_ms}
          onStep={(delta) => applyTiming("end_ms", delta)}
          onSnapToPlayhead={() => applyTiming("end_ms", playheadMs - mask.end_ms)}
        />
      </div>
      <Button
        variant="destructive"
        size="sm"
        className="w-full"
        onClick={() => onDeleteMask(mask.id)}
      >
        <Trash2 data-icon="inline-start" strokeWidth={1.75} />
        Remove overlay
      </Button>
    </div>
  );
}

export const MasksPanel = memo(function MasksPanel({
  masks,
  selectedMaskId,
  playheadMs,
  durationMs,
  onSelect,
  onAddMask,
  onChangeMask,
  onDeleteMask,
  onSeek,
}: MasksPanelProps) {
  const selectedMask = masks.find((m) => m.id === selectedMaskId) ?? null;

  const handleSelectAndSeek = (mask: VideoMask) => {
    onSelect(mask.id);
    onSeek(mask.start_ms);
  };

  return (
    <InspectorGroup
      title="Privacy masks & highlights"
      aside={masks.length > 0 ? <InspNum>{masks.length}</InspNum> : undefined}
    >
      <div className="flex gap-1.5">
        <Button variant="secondary" size="sm" className="flex-1" onClick={() => onAddMask("mask")}>
          <EyeOff data-icon="inline-start" strokeWidth={1.75} />
          Privacy mask
        </Button>
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          onClick={() => onAddMask("highlight")}
        >
          <Sparkles data-icon="inline-start" strokeWidth={1.75} />
          Spotlight
        </Button>
      </div>

      {masks.length > 0 ? (
        <ul className="insp-list">
          {masks.map((mask) => (
            <MaskListItem
              key={mask.id}
              mask={mask}
              selected={mask.id === selectedMaskId}
              activeAtPlayhead={playheadMs >= mask.start_ms && playheadMs <= mask.end_ms}
              onSelectAndSeek={handleSelectAndSeek}
              onDelete={onDeleteMask}
            />
          ))}
        </ul>
      ) : (
        <p className="insp-note">
          Hide sensitive fields or spotlight an area at the current playhead.
        </p>
      )}

      {selectedMask && (
        <SelectedMaskEditor
          mask={selectedMask}
          playheadMs={playheadMs}
          durationMs={durationMs}
          onChangeMask={onChangeMask}
          onDeleteMask={onDeleteMask}
        />
      )}
    </InspectorGroup>
  );
});
