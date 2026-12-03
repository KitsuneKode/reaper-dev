import {
  ChevronLeft,
  ChevronRight,
  Maximize2,
  Pause,
  PictureInPicture2,
  Play,
  Volume1,
  Volume2,
  VolumeX,
} from "lucide-react";
import type { CSSProperties } from "react";
import { Button } from "@/components/ui/button";
import { Hint } from "../../components/hint";
import { formatTimecode } from "../../lib/spring";
import type { VideoProject } from "../../lib/types";
import { nextSpeed } from "./timeline";
import type { VideoPlayer } from "./useVideoPlayer";

function VolumeGlyph({ muted, volume }: { muted: boolean; volume: number }) {
  if (muted || volume === 0) return <VolumeX strokeWidth={1.75} />;
  return volume < 0.5 ? <Volume1 strokeWidth={1.75} /> : <Volume2 strokeWidth={1.75} />;
}

function VolumeSlider({ player, className }: { player: VideoPlayer; className: string }) {
  const level = player.muted ? 0 : player.volume;
  return (
    <input
      type="range"
      className={className}
      aria-label="Volume"
      min={0}
      max={1}
      step={0.01}
      value={level}
      onChange={(e) => player.setVolumeBoth(Number(e.target.value))}
      style={{ "--fill": `${level * 100}%` } as CSSProperties}
    />
  );
}

function FrameStep({
  player,
  dir,
  disabled,
}: {
  player: VideoPlayer;
  dir: 1 | -1;
  disabled?: boolean;
}) {
  const label = dir > 0 ? "Next frame" : "Previous frame";
  return (
    <Hint label={label} keys={[dir > 0 ? "→" : "←"]}>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label={label}
        disabled={disabled}
        onClick={() => {
          player.stepFrames(dir);
          player.flashOsd(`${dir > 0 ? "+" : "−"}1 frame`);
        }}
      >
        {dir > 0 ? <ChevronRight strokeWidth={2} /> : <ChevronLeft strokeWidth={2} />}
      </Button>
    </Hint>
  );
}

interface VideoTransportProps {
  player: VideoPlayer;
  project: VideoProject;
  initialPlayhead: number;
  disabled?: boolean;
  onSpeedChange: (speed: number) => void;
}

export function VideoTransport({
  player,
  project,
  initialPlayhead,
  disabled = false,
  onSpeedChange,
}: VideoTransportProps) {
  const { playing, holdFast, muted } = player;
  const speed = project.trim.speed;
  const upcoming = nextSpeed(speed);
  return (
    <div className="ve-transport">
      <div className="ve-transport-time">
        <span className="mono tnum">
          <span ref={player.timecodeElRef} className="ink-1">
            {formatTimecode(initialPlayhead)}
          </span>
          <span className="ink-3"> / {formatTimecode(project.duration_ms)}</span>
        </span>
        <span ref={player.chapterElRef} className="ve-transport-chapter" />
      </div>
      <div className="ve-transport-c">
        <FrameStep player={player} dir={-1} disabled={disabled} />
        <Hint label={disabled ? "Preparing preview…" : playing ? "Pause" : "Play"} keys={["Space"]}>
          <button
            type="button"
            className="ve-play pressable disabled:pointer-events-none disabled:opacity-45"
            aria-label={disabled ? "Preparing preview" : playing ? "Pause" : "Play"}
            disabled={disabled}
            onClick={player.togglePlay}
          >
            {playing ? (
              <Pause strokeWidth={2} fill="currentColor" />
            ) : (
              <Play strokeWidth={2} fill="currentColor" />
            )}
          </button>
        </Hint>
        <FrameStep player={player} dir={1} disabled={disabled} />
      </div>
      <div className="ve-transport-ctrls">
        <Hint label="Playback speed · hold Space for 2×">
          <button
            type="button"
            className="ve-chip is-button mono tnum pressable"
            data-hot={holdFast ? "true" : undefined}
            aria-label={`Playback speed ${speed}×, switch to ${upcoming}×`}
            onClick={() => onSpeedChange(upcoming)}
          >
            {holdFast ? "2×" : `${speed}×`}
          </button>
        </Hint>
        <Hint label={muted ? "Unmute" : "Mute"} keys={["M"]}>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={muted ? "Unmute" : "Mute"}
            onClick={player.toggleMute}
          >
            <VolumeGlyph muted={muted} volume={player.volume} />
          </Button>
        </Hint>
        <VolumeSlider player={player} className="range ve-volume" />
        <Hint label="Picture in picture" keys={["Shift", "I"]}>
          <Button
            variant="ghost"
            size="icon-sm"
            className="ve-hide-sm"
            aria-label="Picture in picture"
            onClick={() => void player.togglePip()}
          >
            <PictureInPicture2 strokeWidth={1.75} />
          </Button>
        </Hint>
        <Hint label="Fullscreen" keys={["F"]}>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Fullscreen"
            onClick={player.toggleFullscreen}
          >
            <Maximize2 strokeWidth={1.75} />
          </Button>
        </Hint>
      </div>
    </div>
  );
}
