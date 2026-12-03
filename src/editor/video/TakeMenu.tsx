import { Check, Ellipsis, Trash2 } from "lucide-react";
import { type CSSProperties, useId } from "react";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverDescription,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Separator } from "@/components/ui/separator";
import { formatTimecode } from "../../lib/spring";
import type { VoiceOverClip } from "../../lib/types";
import { gainLabel, isActive, takeLabel, takeLength, takeName } from "./voiceover";

export interface TakeActions {
  onChoose: (id: string) => void;
  onGain: (id: string, gain: number) => void;
  onRemove: (id: string) => void;
  onTrim: (id: string, next: VoiceOverClip) => void;
}

export function TakeMenu({
  clip,
  group,
  actions,
}: {
  clip: VoiceOverClip;
  group: VoiceOverClip[];
  actions: TakeActions;
}) {
  const gainId = useId();
  const fill = Math.min(100, Math.max(0, clip.gain * 100));
  return (
    <Popover>
      <PopoverTrigger
        render={
          <button
            type="button"
            className="ve-vo-menu"
            aria-label={`Voice-over at ${formatTimecode(clip.start_ms)}: takes, volume, remove`}
            onPointerDown={(e) => e.stopPropagation()}
          />
        }
      >
        <Ellipsis strokeWidth={2.25} aria-hidden="true" />
      </PopoverTrigger>
      <PopoverContent align="start" sideOffset={6} className="w-60">
        <PopoverHeader>
          <PopoverTitle>Voice-over at {formatTimecode(clip.start_ms)}</PopoverTitle>
          <PopoverDescription>
            {group.length > 1
              ? `${group.length} takes here. The export uses the checked one.`
              : `One take, ${takeLabel(takeLength(clip))}.`}
          </PopoverDescription>
        </PopoverHeader>
        {group.length > 1 && (
          <div role="radiogroup" aria-label="Takes" className="flex flex-col">
            {group.map((c) => (
              <Button
                key={c.id}
                variant="ghost"
                size="sm"
                role="radio"
                aria-checked={isActive(c)}
                className="w-full justify-start"
                onClick={() => actions.onChoose(c.id)}
              >
                <Check
                  data-icon="inline-start"
                  strokeWidth={2.25}
                  className={isActive(c) ? "opacity-100" : "opacity-0"}
                />
                <span className="truncate">
                  {takeName(c, group.length)} · {takeLabel(takeLength(c))}
                </span>
              </Button>
            ))}
          </div>
        )}
        <div className="ve-take-gain">
          <span className="flex items-center justify-between">
            <label htmlFor={gainId}>Volume</label>
            <span className="insp-num">{gainLabel(clip.gain)}</span>
          </span>
          <input
            id={gainId}
            type="range"
            className="range"
            min={0}
            max={1}
            step={0.05}
            value={Math.min(1, clip.gain)}
            aria-valuetext={gainLabel(clip.gain)}
            onChange={(e) => actions.onGain(clip.id, Number(e.target.value))}
            style={{ "--fill": `${fill}%` } as CSSProperties}
          />
        </div>
        <Separator />
        <Button
          variant="destructive"
          size="sm"
          className="w-full justify-start"
          onClick={() => actions.onRemove(clip.id)}
        >
          <Trash2 data-icon="inline-start" strokeWidth={1.75} />
          {group.length > 1 ? "Remove this take" : "Remove the voice-over"}
        </Button>
      </PopoverContent>
    </Popover>
  );
}
