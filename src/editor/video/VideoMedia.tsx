import { useEffect, useMemo, useRef } from "react";
import { mediaUrl } from "../../lib/bridge";
import type { MonitorTrack } from "../../lib/types";
import { detachVideoElement, secondaryMonitorTracks } from "./decoderScheduler";
import type { VideoSources } from "./media";
import type { VideoPlayer } from "./useVideoPlayer";

interface VideoMediaProps {
  player: VideoPlayer;
  sources: VideoSources;
  liveCamActive: boolean;
  monitorTracks: MonitorTrack[];
  demo: boolean;
}

function MonitorVideo({ track, player }: { track: MonitorTrack; player: VideoPlayer }) {
  const { monitorVideosRef, playheadRef, playingRef, renderAt, flushPendingSeek } = player;
  const elRef = useRef<HTMLVideoElement | null>(null);
  const repaintIfPaused = () => {
    if (!playingRef.current) renderAt(playheadRef.current);
  };
  useEffect(() => {
    const map = monitorVideosRef.current;
    return () => {
      const el = elRef.current;
      detachVideoElement(el);
      if (map[track.name] === el) {
        map[track.name] = null;
      }
    };
  }, [monitorVideosRef, track.name]);
  return (
    <video
      ref={(el) => {
        elRef.current = el;
        monitorVideosRef.current[track.name] = el;
      }}
      src={mediaUrl(track.proxy_path || track.video_path) ?? undefined}
      crossOrigin="anonymous"
      className="hidden"
      muted
      playsInline
      preload="metadata"
      onLoadedData={(e) => {
        const offset =
          player.projectRef.current.monitor_tracks?.find((t) => t.name === track.name)
            ?.first_frame_offset_ms ?? 0;
        e.currentTarget.currentTime = Math.max(0, playheadRef.current - offset) / 1000;
        if (playingRef.current) {
          void e.currentTarget.play().catch(() => undefined);
        } else {
          repaintIfPaused();
        }
      }}
      onSeeked={(e) => {
        if (!flushPendingSeek(e.currentTarget)) repaintIfPaused();
      }}
    />
  );
}

function MainVideo({
  src,
  primaryMonitorNames,
  player,
}: {
  src: string;
  primaryMonitorNames: string[];
  player: VideoPlayer;
}) {
  const {
    videoRef,
    monitorVideosRef,
    playheadRef,
    playingRef,
    renderAt,
    applyMediaRate,
    clearBuffering,
    flushPendingSeek,
  } = player;
  useEffect(() => {
    const el = videoRef.current;
    const map = monitorVideosRef.current;
    for (const name of primaryMonitorNames) {
      map[name] = el;
    }
    return () => {
      for (const name of primaryMonitorNames) {
        if (map[name] === el) {
          map[name] = null;
        }
      }
    };
  }, [videoRef, monitorVideosRef, primaryMonitorNames]);
  return (
    <video
      ref={videoRef}
      src={src}
      crossOrigin="anonymous"
      className="hidden"
      playsInline
      preload="auto"
      onWaiting={player.markBuffering}
      onPlaying={clearBuffering}
      onPause={clearBuffering}
      onCanPlay={clearBuffering}
      onSeeked={(e) => {
        clearBuffering();
        if (!flushPendingSeek(e.currentTarget) && !playingRef.current) {
          renderAt(playheadRef.current);
        }
      }}
      onLoadedData={(e) => {
        clearBuffering();
        applyMediaRate();
        e.currentTarget.currentTime = playheadRef.current / 1000;
        renderAt(playheadRef.current);
      }}
      onEnded={() => player.setPlayingBoth(false)}
    />
  );
}

function MixAudio({ src, player }: { src: string; player: VideoPlayer }) {
  const { mixAudioRef, playheadRef, playingRef, applyMediaRate, syncMixAudio } = player;
  return (
    <audio
      ref={mixAudioRef}
      src={src}
      crossOrigin="anonymous"
      className="hidden"
      preload="auto"
      onLoadedData={(e) => {
        applyMediaRate();
        syncMixAudio(playheadRef.current, true);
        if (playingRef.current) void e.currentTarget.play().catch(() => undefined);
      }}
    />
  );
}

export function VideoMedia({
  player,
  sources,
  liveCamActive,
  monitorTracks,
  demo,
}: VideoMediaProps) {
  const webcamSrc = liveCamActive ? undefined : (sources.webcamFileSrc ?? undefined);
  const { secondary, primaryMonitorNames } = useMemo(
    () => secondaryMonitorTracks(monitorTracks, sources.videoSrc),
    [monitorTracks, sources.videoSrc],
  );
  return (
    <>
      {sources.videoSrc && (
        <MainVideo
          src={sources.videoSrc}
          primaryMonitorNames={primaryMonitorNames}
          player={player}
        />
      )}
      {sources.mixAudioSrc && <MixAudio src={sources.mixAudioSrc} player={player} />}
      <video
        ref={player.webcamVideoRef}
        src={webcamSrc}
        crossOrigin="anonymous"
        className="hidden"
        muted
        playsInline
        preload="auto"
        onLoadedData={player.syncWebcam}
        onSeeked={() => {
          if (!player.playingRef.current) player.renderAt(player.playheadRef.current);
        }}
      />
      <video ref={player.pipVideoRef} className="hidden" muted playsInline />
      {!demo && secondary.map((t) => <MonitorVideo key={t.name} track={t} player={player} />)}
    </>
  );
}
