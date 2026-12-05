import {
  ChevronDown,
  EyeOff,
  Headphones,
  Mic,
  Scissors,
  Square,
  Trash2,
  VolumeX,
  Wand2,
  ZoomIn,
  ZoomOut,
} from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { MicDevices } from "./useMicDevices";
import { Separator } from "@/components/ui/separator";
import type { CSSProperties } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Toggle } from "@/components/ui/toggle";
import type { AudioMixConfig } from "../../lib/types";
import { Hint } from "../../components/hint";
import { TL_ZOOM_MAX, TL_ZOOM_MIN } from "./constants";
import { steppedTimelineZoom, timelineZoomLabel } from "./timeline";
import type { MarkEdits } from "./useMarkEdits";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoTasks } from "./useVideoTasks";
import type { VoiceOver } from "./useVoiceOver";
import { takeLabel } from "./voiceover";
import { PAUSE_CUT_MS } from "./projectEdits";

interface TimelineToolbarProps {
  edits: VideoEdits;
  marks: MarkEdits;
  tasks: VideoTasks;
  hasSelection: boolean;
  markSelected: boolean;
  summary: string | null;
  tlZoom: number;
  onZoom: (z: number) => void;
  voice: VoiceOver;
  mics: MicDevices;
  hasTakes: boolean;
  track: Pick<AudioMixConfig, "voiceover_mute" | "voiceover_solo">;
}

function MicPicker({ mics }: { mics: MicDevices }) {
  return (
    <DropdownMenu onOpenChange={(open) => open && void mics.refresh()}>
      <Hint label="Voice-over microphone">
        <DropdownMenuTrigger
          render={
            <Button variant="ghost" size="icon-xs" aria-label="Choose the voice-over microphone" />
          }
        >
          <ChevronDown strokeWidth={1.75} />
        </DropdownMenuTrigger>
      </Hint>
      <DropdownMenuContent align="start" className="min-w-56">
        <DropdownMenuRadioGroup value={mics.chosen} onValueChange={(v) => mics.choose(String(v))}>
          <DropdownMenuLabel>Voice-over microphone</DropdownMenuLabel>
          <DropdownMenuRadioItem value="">System default</DropdownMenuRadioItem>
          {mics.devices.map((d) => (
            <DropdownMenuRadioItem key={d.id} value={d.id}>
              <span className="truncate">{d.label}</span>
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

const METER_BARS = [
  { id: "l2", w: 0.35 },
  { id: "l1", w: 0.7 },
  { id: "c", w: 1 },
  { id: "r1", w: 0.7 },
  { id: "r2", w: 0.35 },
];

function TrackAudition({
  voice,
  track,
}: {
  voice: VoiceOver;
  track: Pick<AudioMixConfig, "voiceover_mute" | "voiceover_solo">;
}) {
  return (
    <span className="ve-vo-split" role="group" aria-label="Voice-over track">
      <Hint label={track.voiceover_mute ? "Unmute the voice-over" : "Mute the voice-over"}>
        <Toggle
          size="xs"
          aria-label="Mute the voice-over track"
          pressed={Boolean(track.voiceover_mute)}
          onPressedChange={() => voice.toggleTrack("mute")}
        >
          <VolumeX strokeWidth={1.75} />
        </Toggle>
      </Hint>
      <Hint
        label={track.voiceover_solo ? "Hear everything again" : "Hear only the voice-over (solo)"}
      >
        <Toggle
          size="xs"
          aria-label="Solo the voice-over track"
          pressed={Boolean(track.voiceover_solo)}
          onPressedChange={() => voice.toggleTrack("solo")}
        >
          <Headphones strokeWidth={1.75} />
        </Toggle>
      </Hint>
    </span>
  );
}

function VoiceOverButton({ voice, mics }: { voice: VoiceOver; mics: MicDevices }) {
  const { phase, level, elapsed } = voice;
  if (phase.kind === "arming") {
    return (
      <Button
        variant="recording"
        size="sm"
        aria-label="Waiting for the microphone. Press to cancel."
        onClick={voice.toggle}
      >
        <Spinner data-icon="inline-start" />
        <span className="ve-hide-sm">Microphone…</span>
      </Button>
    );
  }
  if (phase.kind === "count") {
    return (
      <Button
        variant="recording"
        size="sm"
        aria-label={`Voice-over starts in ${phase.n}. Press to cancel.`}
        onClick={voice.toggle}
      >
        <span className="ve-vo-count tnum" aria-live="assertive">
          {phase.n}
        </span>
        <span className="ve-hide-sm">Get ready</span>
      </Button>
    );
  }
  if (phase.kind === "recording") {
    return (
      <Button variant="recording" size="sm" aria-label="Stop the voice-over" onClick={voice.toggle}>
        <Square data-icon="inline-start" strokeWidth={0} className="fill-current" />
        <span className="ve-vo-meter" aria-hidden="true">
          {METER_BARS.map((b) => (
            <span
              key={b.id}
              style={{ scale: `1 ${Math.max(0.15, Math.min(1, level * b.w * 1.6))}` }}
            />
          ))}
        </span>
        <span className="tnum">{takeLabel(elapsed)}</span>
      </Button>
    );
  }
  return (
    <span className="ve-vo-split" data-tour="voiceover">
      <Hint label="Record a voice-over from the playhead (Esc cancels)" keys={["V"]}>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Record a voice-over from the playhead"
          disabled={phase.kind === "saving"}
          onClick={voice.toggle}
        >
          {phase.kind === "saving" ? <Spinner /> : <Mic strokeWidth={1.75} />}
        </Button>
      </Hint>
      {phase.kind === "idle" && <MicPicker mics={mics} />}
    </span>
  );
}

function ZoomControl({ tlZoom, onZoom }: { tlZoom: number; onZoom: (z: number) => void }) {
  const fill = ((tlZoom - TL_ZOOM_MIN) / (TL_ZOOM_MAX - TL_ZOOM_MIN)) * 100;
  return (
    <div className="ve-tl-zoom">
      <Hint label="Zoom out" keys={["Ctrl", "Scroll"]}>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Zoom timeline out"
          disabled={tlZoom <= TL_ZOOM_MIN}
          onClick={() => onZoom(steppedTimelineZoom(tlZoom, -1))}
        >
          <ZoomOut strokeWidth={1.75} />
        </Button>
      </Hint>
      <input
        type="range"
        className="range"
        aria-label="Timeline zoom"
        aria-valuetext={timelineZoomLabel(tlZoom)}
        min={TL_ZOOM_MIN}
        max={TL_ZOOM_MAX}
        step={0.25}
        value={tlZoom}
        onChange={(e) => onZoom(Number(e.target.value))}
        style={{ "--fill": `${fill}%` } as CSSProperties}
      />
      <Hint label="Zoom in" keys={["Ctrl", "Scroll"]}>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Zoom timeline in"
          disabled={tlZoom >= TL_ZOOM_MAX}
          onClick={() => onZoom(steppedTimelineZoom(tlZoom, 1))}
        >
          <ZoomIn strokeWidth={1.75} />
        </Button>
      </Hint>
      <Hint label="Fit the whole clip">
        <button
          type="button"
          className="insp-num ve-hide-sm ve-tl-zoom-val pressable"
          aria-label={`Timeline zoom ${timelineZoomLabel(tlZoom)}, reset to fit`}
          disabled={tlZoom <= TL_ZOOM_MIN}
          onClick={() => onZoom(TL_ZOOM_MIN)}
        >
          {timelineZoomLabel(tlZoom)}
        </button>
      </Hint>
    </div>
  );
}

export function TimelineToolbar({
  edits,
  marks,
  tasks,
  hasSelection,
  markSelected,
  summary,
  tlZoom,
  onZoom,
  voice,
  mics,
  hasTakes,
  track,
}: TimelineToolbarProps) {
  return (
    <div className="ve-tl-toolbar">
      <div className="flex min-w-0 items-center gap-0.5">
        <Hint
          label={markSelected ? "Delete selected region" : "Delete selected zoom"}
          keys={["Del"]}
        >
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={markSelected ? "Delete selected region" : "Delete selected zoom"}
            disabled={!hasSelection && !markSelected}
            onClick={markSelected ? marks.deleteSelectedMark : edits.deleteSelectedZoom}
          >
            <Trash2 strokeWidth={1.75} />
          </Button>
        </Hint>
        <Hint label={`Remove next ${PAUSE_CUT_MS / 1000} s`} keys={["S"]}>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={`Remove the next ${PAUSE_CUT_MS / 1000} s from the playhead`}
            onClick={edits.cutAtPlayhead}
          >
            <Scissors strokeWidth={1.75} />
          </Button>
        </Hint>
        <Hint label="Add zoom at playhead" keys={["Z"]}>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Add zoom at playhead"
            onClick={edits.addZoomAtPlayhead}
          >
            <ZoomIn strokeWidth={1.75} />
          </Button>
        </Hint>
        <Hint label="Hide a region at the playhead" keys={["H"]}>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Hide a region at the playhead"
            onClick={marks.addMarkAtPlayhead}
          >
            <EyeOff strokeWidth={1.75} />
          </Button>
        </Hint>
        <VoiceOverButton voice={voice} mics={mics} />
        {hasTakes && voice.phase.kind === "idle" && <TrackAudition voice={voice} track={track} />}
        <Separator orientation="vertical" className="ve-sep" />
        <Hint label={tasks.analyzing ? "Stop looking for pauses" : "Find long pauses in the audio"}>
          <Button
            variant="ghost"
            size="sm"
            aria-label={tasks.analyzing ? "Stop detecting pauses" : "Detect pauses"}
            aria-busy={tasks.analyzing}
            onClick={() =>
              tasks.analyzing ? tasks.cancelTask("analyze") : void tasks.detectSilences()
            }
          >
            {tasks.analyzing ? (
              <Spinner data-icon="inline-start" />
            ) : (
              <Wand2 data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />
            )}
            <span className="ve-hide-sm">{tasks.analyzing ? "Stop" : "Detect pauses"}</span>
          </Button>
        </Hint>
        <span className="ve-tl-summary ve-hide-sm truncate">{summary ?? ""}</span>
      </div>
      <ZoomControl tlZoom={tlZoom} onZoom={onZoom} />
    </div>
  );
}
