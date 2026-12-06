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
import { formatTimecode, outputDurationMs } from "../../lib/spring";
import {
  formatFrameTimecode,
  nextQuality,
  type PreviewQuality,
  QUALITY_HINT,
  QUALITY_LABEL,
} from "./previewSettings";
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

function FrameStep({ player, dir }: { player: VideoPlayer; dir: 1 | -1 }) {
  const label = dir > 0 ? "Next frame" : "Previous frame";
  return (
    <Hint label={label} keys={[dir > 0 ? "→" : "←"]}>
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label={label}
        onClick={() => {
          player.stepFrames(dir);
          player.flashOsd(`${dir > 0 ? "+" : "−"}1 frame`);
        }}
      >
        {dir > 0 ? <ChevronRight strokeWidth={1.75} /> : <ChevronLeft strokeWidth={1.75} />}
      </Button>
    </Hint>
  );
}

interface VideoTransportProps {
  player: VideoPlayer;
  project: VideoProject;
  initialPlayhead: number;
  onSpeedChange: (speed: number) => void;
  quality: PreviewQuality;
  onQuality: (quality: PreviewQuality) => void;
}

export function VideoTransport({
  player,
  project,
  initialPlayhead,
  onSpeedChange,
  quality,
  onQuality,
}: VideoTransportProps) {
  const { playing, holdFast, muted, frameClock } = player;
  const clock = (ms: number) =>
    frameClock ? formatFrameTimecode(ms, project.fps) : formatTimecode(ms);
  const speed = project.trim.speed;
  const upcoming = nextSpeed(speed);
  const outDur = outputDurationMs(project.trim);
  const editedDur = Math.abs(outDur - project.duration_ms) >= 100;
  return (
    <div className="ve-transport">
      <div className="ve-transport-time">
        <Hint
          label={
            frameClock
              ? "Show seconds"
              : editedDur
                ? `Output ${formatTimecode(outDur)} · Raw ${formatTimecode(project.duration_ms)} (${project.fps} fps)`
                : `Show frames (${project.fps} fps)`
          }
        >
          <button
            type="button"
            className="ve-clock mono tnum pressable"
            aria-pressed={frameClock}
            aria-label={
              frameClock ? "Timecode in frames, show seconds" : "Timecode in seconds, show frames"
            }
            onClick={() => player.setFrameClock(!frameClock)}
          >
            <span ref={player.timecodeElRef} className="ink-1">
              {clock(player.playheadRef.current ?? initialPlayhead)}
            </span>
            <span className="ink-3">
              {" "}
              / {clock(editedDur ? outDur : project.duration_ms)}
            </span>
          </button>
        </Hint>
        <span ref={player.chapterElRef} className="ve-transport-chapter" />
      </div>
      <div className="ve-transport-c">
        <FrameStep player={player} dir={-1} />
        <Hint label={playing ? "Pause" : "Play"} keys={["Space"]}>
          <button
            type="button"
            className="ve-play pressable"
            aria-label={playing ? "Pause" : "Play"}
            onClick={player.togglePlay}
          >
            {playing ? (
              <Pause strokeWidth={1.75} fill="currentColor" />
            ) : (
              <Play strokeWidth={1.75} fill="currentColor" />
            )}
          </button>
        </Hint>
        <FrameStep player={player} dir={1} />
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
        <Hint label={QUALITY_HINT[quality]}>
          <button
            type="button"
            className="ve-chip is-button pressable ve-hide-sm"
            aria-label={`Preview quality ${QUALITY_LABEL[quality]}, switch to ${QUALITY_LABEL[nextQuality(quality)]}`}
            onClick={() => onQuality(nextQuality(quality))}
          >
            {QUALITY_LABEL[quality]}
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
