import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useDelayedFlag, useFlash } from "../../hooks/useFlash";
import {
  chapterTitleAt,
  formatTimecode,
  skipCutAt,
  sourceToOutputMs,
  speedAtSourceMs,
} from "../../lib/spring";
import { cameraTimeMs } from "../../lib/cameraSync";
import { monitorsInUse } from "../../lib/monitorTransition";
import type { CameraSync, VideoProject } from "../../lib/types";
import { effectiveWatermark } from "../../lib/watermark";
import { readJsonPref, writeJsonPref } from "../../lib/prefs";
import { drawRawFrame, drawVideoComposite, onBackdropImageReady } from "../composite";
import { FRAME_CLOCK_KEY, formatFrameTimecode } from "./previewSettings";
import { SHUTTLE_MAX } from "./constants";
import { shouldForgetPlayhead } from "./projectEdits";
import {
  frameStepTarget,
  mediaPlaybackRate,
  mixDriftCorrection,
  monitorTrackMs,
  nextShuttle,
  reverseStepTarget,
} from "./timeline";

export type HoldSource = "space" | "pointer";

interface HoldState {
  active: boolean;
  wasPlaying: boolean;
  source: HoldSource | null;
}

type MonitorVideos = Record<string, HTMLVideoElement | null>;

const IDLE_HOLD: HoldState = { active: false, wasPlaying: false, source: null };
const OSD_MS = 900;
const SPINNER_DELAY_MS = 300;
const HOLD_RATE = 2;
const WEBCAM_RESEEK_S = 0.15;
const WEBCAM_NUDGE_PER_S = 6;
const WEBCAM_NUDGE_MAX = 0.5;
const WEBCAM_TAIL_S = 0.05;
const REVERSE_SAFETY_MS = 250;
const REVERSE_MAX_STEP_MS = 250;

export interface ShuttleState {
  dir: -1 | 0 | 1;
  rate: number;
}

const IDLE_SHUTTLE: ShuttleState = { dir: 0, rate: 1 };

function eachMonitor(
  videos: MonitorVideos,
  project: Pick<VideoProject, "monitor_tracks">,
  sourceMs: number,
  fn: (v: HTMLVideoElement, trackMs: number, name: string) => void,
) {
  const tracks = new Map(project.monitor_tracks?.map((t) => [t.name, t]));
  for (const [name, v] of Object.entries(videos)) {
    if (v) fn(v, monitorTrackMs(sourceMs, tracks.get(name)), name);
  }
}

/** Plays and aligns the monitor videos the preview draws now or within MONITOR_PRESTART_MS. */
function playMonitorsInUse(
  videos: MonitorVideos,
  project: VideoProject,
  sourceMs: number,
  slopMs: number,
) {
  const inUse = monitorsInUse(project, sourceMs);
  eachMonitor(videos, project, sourceMs, (mv, trackMs, name) => {
    if (!inUse.has(name)) {
      if (!mv.paused) mv.pause();
      return;
    }
    if (mv.readyState < 1) return;
    alignMedia(mv, trackMs, slopMs);
    if (mv.paused) playQuietly(mv);
  });
}

/** Seeks only the monitor videos the preview draws at (or just after) `sourceMs`. */
function seekMonitorsInUse(videos: MonitorVideos, project: VideoProject, sourceMs: number) {
  const inUse = monitorsInUse(project, sourceMs);
  eachMonitor(videos, project, sourceMs, (mv, trackMs, name) => {
    if (inUse.has(name) && mv.readyState >= 1) mv.currentTime = trackMs / 1000;
  });
}

function playQuietly(el: HTMLMediaElement) {
  void el.play().catch(() => undefined);
}

function releasePipStream(pv: HTMLVideoElement | null) {
  if (!pv) return;
  const s = pv.srcObject;
  if (s instanceof MediaStream) for (const t of s.getTracks()) t.stop();
  pv.srcObject = null;
}

function alignMedia(el: HTMLMediaElement, ms: number, slopMs: number) {
  if (Math.abs(el.currentTime * 1000 - ms) > slopMs) el.currentTime = ms / 1000;
}

function recordedWebcam(el: HTMLVideoElement | null): HTMLVideoElement | null {
  return el && !el.srcObject && el.readyState >= 1 ? el : null;
}

function webcamTimeAt(el: HTMLMediaElement, sync: CameraSync | null | undefined, ms: number) {
  const at = cameraTimeMs(sync, ms);
  const t = Math.max(0, at.cameraMs / 1000);
  const target = Number.isFinite(el.duration) && el.duration > 0 ? Math.min(t, el.duration) : t;
  return { target, live: at.live };
}

function alignWebcam(
  el: HTMLVideoElement | null,
  sync: CameraSync | null | undefined,
  ms: number,
  slopS: number,
) {
  const wv = recordedWebcam(el);
  if (!wv) return null;
  const { target, live } = webcamTimeAt(wv, sync, ms);
  if (Math.abs(wv.currentTime - target) > (live ? slopS : 0.001)) wv.currentTime = target;
  return { wv, target, live };
}

/** Keeps a playing camera on the screen clock by nudging its rate, seeking only when far off. */
function followWebcam(
  el: HTMLVideoElement | null,
  sync: CameraSync | null | undefined,
  ms: number,
  rate = 1,
  screenStalled = false,
) {
  const wv = recordedWebcam(el);
  if (!wv) return;
  const { target, live } = webcamTimeAt(wv, sync, ms);
  const drift = wv.currentTime - target;
  const hold = !live || screenStalled;
  if ((hold || wv.paused || Math.abs(drift) > WEBCAM_RESEEK_S) && Math.abs(drift) > 0.001)
    wv.currentTime = target;
  if (hold) {
    if (!wv.paused) wv.pause();
    return;
  }
  const nudge = Math.max(
    -WEBCAM_NUDGE_MAX,
    Math.min(WEBCAM_NUDGE_MAX, -drift * WEBCAM_NUDGE_PER_S),
  );
  wv.playbackRate = Math.max(0.0625, rate * (1 + nudge));
  if (wv.paused && target < wv.duration - WEBCAM_TAIL_S) playQuietly(wv);
}

function onEveryCameraFrame(el: HTMLVideoElement, fn: () => void): () => void {
  if (typeof el.requestVideoFrameCallback === "function") {
    const id = el.requestVideoFrameCallback(fn);
    return () => el.cancelVideoFrameCallback(id);
  }
  const id = requestAnimationFrame(fn);
  return () => cancelAnimationFrame(id);
}

function nextFrameMs(
  p: VideoProject,
  vid: HTMLVideoElement | null,
  from: number,
  dt: number,
  rate: number,
  presentedMs?: number,
) {
  if (vid && !p.demo_mode && vid.readyState >= 2) {
    const at = presentedMs ?? vid.currentTime * 1000;
    const skipped = skipCutAt(at, p.trim.cuts);
    if (skipped !== at) vid.currentTime = skipped / 1000;
    return { ms: skipped, jumped: skipped !== at };
  }
  return { ms: skipCutAt(from + Math.min(64, dt) * rate, p.trim.cuts), jumped: false };
}

/** The screen frame on display, or -1 while the screen is still seeking to it. */
function screenShownMs(vid: HTMLVideoElement | null, presentedMs: number | undefined) {
  if (presentedMs !== undefined) return presentedMs;
  return vid && !vid.seeking && !vid.paused ? vid.currentTime * 1000 : -1;
}

type FrameTick = (now: number, presentedMs?: number) => void;

export function canFollowVideoClock(
  vid: HTMLVideoElement | null,
  demo: boolean | undefined,
): vid is HTMLVideoElement {
  return Boolean(
    vid &&
    !demo &&
    typeof vid.requestVideoFrameCallback === "function" &&
    vid.readyState >= 2 &&
    !vid.paused &&
    !vid.seeking &&
    !vid.ended,
  );
}

function scheduleFrame(
  vid: HTMLVideoElement | null,
  demo: boolean | undefined,
  tick: FrameTick,
): () => void {
  if (canFollowVideoClock(vid, demo)) {
    const id = vid.requestVideoFrameCallback((now, meta) => tick(now, meta.mediaTime * 1000));
    return () => vid.cancelVideoFrameCallback(id);
  }
  const id = requestAnimationFrame((now) => tick(now));
  return () => cancelAnimationFrame(id);
}

interface PlayerOptions {
  project: VideoProject;
  initialPlayhead: number;
  storageKey: string;
  mixAudioSrc: string | null;
  aimActive: boolean;
}

export function useVideoPlayer({
  project,
  initialPlayhead,
  storageKey,
  mixAudioSrc,
  aimActive,
}: PlayerOptions) {
  const [playing, setPlaying] = useState(false);
  const [holdFast, setHoldFast] = useState(false);
  const [volume, setVolume] = useState(0.9);
  const [muted, setMuted] = useState(false);
  const [shuttleState, setShuttleState] = useState<ShuttleState>(IDLE_SHUTTLE);
  const { value: osd, show: showOsd } = useFlash<string>();
  const [frameClock, setFrameClockState] = useState(() =>
    readJsonPref(FRAME_CLOCK_KEY, (v): v is boolean => typeof v === "boolean", false),
  );
  const frameClockRef = useRef(frameClock);
  const [comparing, setComparing] = useState(false);
  const compareRef = useRef(false);
  /** Composite frames drawn so far, for the stats panel's preview fps. */
  const drawCountRef = useRef(0);
  const buffering = useDelayedFlag(SPINNER_DELAY_MS);

  const projectRef = useRef(project);
  const playheadRef = useRef(initialPlayhead);
  const playingRef = useRef(false);
  const aimRef = useRef(aimActive);
  const holdRef = useRef<HoldState>(IDLE_HOLD);
  const volumeRef = useRef(0.9);
  const mutedRef = useRef(false);
  const voiceMuteRef = useRef(false);
  const soloMuteRef = useRef(false);
  const mixActiveRef = useRef(Boolean(mixAudioSrc));
  const trackWidthRef = useRef(800);
  const tlZoomRef = useRef(1);
  const chapterRef = useRef<string | null>(null);
  const scrubRef = useRef<{ id: number; wasPlaying: boolean } | null>(null);
  const shuttleRef = useRef<ShuttleState>(IDLE_SHUTTLE);
  const reverseStopRef = useRef<(() => void) | null>(null);

  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const mixAudioRef = useRef<HTMLAudioElement>(null);
  const mixRateRef = useRef(1);
  const lastMixAdjustRef = useRef(0);
  const webcamVideoRef = useRef<HTMLVideoElement>(null);
  const pipVideoRef = useRef<HTMLVideoElement>(null);
  const monitorVideosRef = useRef<MonitorVideos>({});
  const tlScrollRef = useRef<HTMLDivElement>(null);
  const playheadElRef = useRef<HTMLDivElement>(null);
  const overviewPlayheadElRef = useRef<HTMLDivElement>(null);
  const timecodeElRef = useRef<HTMLSpanElement>(null);
  const chapterElRef = useRef<HTMLSpanElement>(null);

  const flashOsd = useCallback((msg: string) => showOsd(msg, OSD_MS), [showOsd]);

  const drawFrame = useCallback((p: VideoProject, aiming: boolean, ms: number) => {
    const c = canvasRef.current;
    if (!c || c.width === 0) return;
    drawCountRef.current += 1;
    if (compareRef.current) {
      drawRawFrame(c, videoRef.current, p, ms);
      return;
    }
    drawVideoComposite(
      c,
      aiming ? { ...p, zooms: [] } : p,
      ms,
      {
        video: videoRef.current,
        webcam: webcamVideoRef.current,
        monitors: monitorVideosRef.current,
      },
      { watermark: effectiveWatermark(p) },
    );
  }, []);

  const renderAt = useCallback(
    (ms: number) => drawFrame(projectRef.current, aimRef.current, ms),
    [drawFrame],
  );

  const followPlayhead = useCallback((x: number) => {
    const sc = tlScrollRef.current;
    if (!sc || tlZoomRef.current <= 1 || scrubRef.current) return;
    const left = sc.scrollLeft;
    if (x < left || x > left + sc.clientWidth - 48) sc.scrollLeft = Math.max(0, x - 48);
  }, []);

  const syncUi = useCallback(
    (ms: number) => {
      const p = projectRef.current;
      const x = (ms / Math.max(1, p.duration_ms)) * trackWidthRef.current;
      followPlayhead(x);
      if (playheadElRef.current) playheadElRef.current.style.transform = `translate3d(${x}px,0,0)`;
      if (overviewPlayheadElRef.current)
        overviewPlayheadElRef.current.style.left = `${(ms / Math.max(1, p.duration_ms)) * 100}%`;
      if (timecodeElRef.current)
        timecodeElRef.current.textContent = frameClockRef.current
          ? formatFrameTimecode(ms, p.fps)
          : formatTimecode(ms);
      const ch = chapterTitleAt(ms, p.chapters, p.zooms);
      if (ch === chapterRef.current) return;
      chapterRef.current = ch;
      if (chapterElRef.current) chapterElRef.current.textContent = ch ?? "";
    },
    [followPlayhead],
  );

  const syncMixAudio = useCallback((sourceMs: number, force = false) => {
    const a = mixAudioRef.current;
    if (!a || !mixActiveRef.current || a.readyState < 1) return;
    const target = sourceToOutputMs(sourceMs, projectRef.current.trim) / 1000;
    const { reseek, factor } = mixDriftCorrection((a.currentTime - target) * 1000);
    const now = performance.now();
    if (!force && (reseek || factor !== 1) && now - lastMixAdjustRef.current < 350) return;
    if (force || reseek) {
      a.currentTime = target;
      lastMixAdjustRef.current = now;
    }
    const baseRate = mixRateRef.current;
    const rate = baseRate * (force || reseek ? 1 : factor);
    const wantPitch = Math.abs(baseRate - 1) > 0.02;
    if ("preservesPitch" in a && a.preservesPitch !== wantPitch) a.preservesPitch = wantPitch;
    if (Math.abs(a.playbackRate - rate) > 1e-3) {
      a.playbackRate = rate;
      if (!force) lastMixAdjustRef.current = now;
    }
  }, []);

  const setPlayingBoth = useCallback((next: boolean) => {
    playingRef.current = next;
    setPlaying(next);
  }, []);

  const setShuttleBoth = useCallback((next: ShuttleState) => {
    shuttleRef.current = next;
    setShuttleState(next);
  }, []);

  const seekTo = useCallback(
    (ms: number) => {
      const { trim } = projectRef.current;
      const clamped = skipCutAt(Math.max(trim.start_ms, Math.min(trim.end_ms, ms)), trim.cuts);
      playheadRef.current = clamped;
      const vid = videoRef.current;
      if (vid && vid.readyState >= 1) vid.currentTime = clamped / 1000;
      seekMonitorsInUse(monitorVideosRef.current, projectRef.current, clamped);
      alignWebcam(webcamVideoRef.current, projectRef.current.camera_sync, clamped, 0.001);
      syncMixAudio(clamped, true);
      renderAt(clamped);
      syncUi(clamped);
      return clamped;
    },
    [renderAt, syncUi, syncMixAudio],
  );

  const persistPlayhead = useCallback(() => {
    const ms = playheadRef.current;
    try {
      if (shouldForgetPlayhead(ms, projectRef.current.duration_ms))
        window.localStorage.removeItem(storageKey);
      else window.localStorage.setItem(storageKey, String(Math.round(ms)));
    } catch {
      return;
    }
  }, [storageKey]);

  const stopReverse = useCallback(() => {
    reverseStopRef.current?.();
    reverseStopRef.current = null;
  }, []);

  const playbackRate = useCallback((speed?: number) => {
    const p = projectRef.current;
    const baseSpeed = speed ?? speedAtSourceMs(playheadRef.current, p.trim);
    return mediaPlaybackRate(
      baseSpeed,
      holdRef.current.active ? HOLD_RATE : null,
      shuttleRef.current,
    );
  }, []);

  const togglePlay = useCallback(() => {
    stopReverse();
    setShuttleBoth(IDLE_SHUTTLE);
    const { trim } = projectRef.current;
    if (!playingRef.current && playheadRef.current >= trim.end_ms - 30) seekTo(trim.start_ms);
    setPlayingBoth(!playingRef.current);
  }, [seekTo, setPlayingBoth, setShuttleBoth, stopReverse]);

  const applyMediaRate = useCallback(
    (speed = speedAtSourceMs(playheadRef.current, projectRef.current.trim)) => {
      const rate = playbackRate(speed);
      const vid = videoRef.current;
      if (vid) {
        vid.defaultPlaybackRate = rate;
        vid.playbackRate = rate;
        vid.volume = volumeRef.current;
        vid.muted =
          mutedRef.current || mixActiveRef.current || voiceMuteRef.current || soloMuteRef.current;
      }
      eachMonitor(monitorVideosRef.current, projectRef.current, playheadRef.current, (mv) => {
        mv.defaultPlaybackRate = rate;
        mv.playbackRate = rate;
        mv.muted = true;
      });
      const wv = webcamVideoRef.current;
      if (wv && !wv.srcObject) {
        wv.defaultPlaybackRate = rate;
        wv.playbackRate = rate;
        wv.muted = true;
      }
      const mix = mixAudioRef.current;
      if (mix) {
        mixRateRef.current = rate / Math.max(0.25, speed);
        const wantPitch = Math.abs(mixRateRef.current - 1) > 0.02;
        if ("preservesPitch" in mix && mix.preservesPitch !== wantPitch)
          mix.preservesPitch = wantPitch;
        if (Math.abs(mix.playbackRate - mixRateRef.current) > 1e-3)
          mix.playbackRate = mixRateRef.current;
        mix.volume = volumeRef.current;
        mix.muted = mutedRef.current || !mixActiveRef.current || voiceMuteRef.current;
      }
    },
    [playbackRate],
  );

  const setVoiceMute = useCallback(
    (on: boolean) => {
      voiceMuteRef.current = on;
      applyMediaRate();
    },
    [applyMediaRate],
  );

  const setSourceSolo = useCallback(
    (on: boolean) => {
      if (soloMuteRef.current === on) return;
      soloMuteRef.current = on;
      applyMediaRate();
    },
    [applyMediaRate],
  );

  /** How fast the output clock runs against the wall clock (1 in plain playback). */
  const outputRate = useCallback(
    () => playbackRate() / speedAtSourceMs(playheadRef.current, projectRef.current.trim),
    [playbackRate],
  );

  const stepFrames = useCallback(
    (frames: number) => {
      stopReverse();
      setShuttleBoth(IDLE_SHUTTLE);
      if (playingRef.current) setPlayingBoth(false);
      const p = projectRef.current;
      return seekTo(frameStepTarget(playheadRef.current, frames, p.fps));
    },
    [seekTo, setPlayingBoth, setShuttleBoth, stopReverse],
  );

  const runReverse = useCallback(() => {
    if (reverseStopRef.current) return;
    let last = performance.now();
    let raf = 0;
    let timer = 0;
    let waitingOn: HTMLVideoElement | null = null;
    const clear = () => {
      cancelAnimationFrame(raf);
      window.clearTimeout(timer);
      waitingOn?.removeEventListener("seeked", onSeeked);
      waitingOn = null;
    };
    const finish = (idle: boolean) => {
      clear();
      reverseStopRef.current = null;
      if (idle) setShuttleBoth(IDLE_SHUTTLE);
    };
    const step = () => {
      clear();
      const s = shuttleRef.current;
      const p = projectRef.current;
      const { trim } = p;
      if (s.dir >= 0 || scrubRef.current) {
        finish(s.dir < 0);
        return;
      }
      const now = performance.now();
      const dt = Math.min(REVERSE_MAX_STEP_MS, now - last);
      last = now;
      const wanted = reverseStepTarget(playheadRef.current, dt, s.rate, trim);
      const landed = seekTo(Math.max(trim.start_ms, wanted));
      if (landed <= trim.start_ms) {
        finish(true);
        return;
      }
      const vid = videoRef.current;
      if (vid && !p.demo_mode && vid.readyState >= 1 && vid.seeking) {
        waitingOn = vid;
        vid.addEventListener("seeked", onSeeked, { once: true });
        timer = window.setTimeout(step, REVERSE_SAFETY_MS);
        return;
      }
      raf = requestAnimationFrame(step);
    };
    function onSeeked() {
      waitingOn = null;
      window.clearTimeout(timer);
      raf = requestAnimationFrame(step);
    }
    reverseStopRef.current = clear;
    raf = requestAnimationFrame(step);
  }, [seekTo, setShuttleBoth]);

  const shuttle = useCallback(
    (dir: -1 | 0 | 1): ShuttleState => {
      if (dir === 0) {
        stopReverse();
        setShuttleBoth(IDLE_SHUTTLE);
        applyMediaRate();
        setPlayingBoth(false);
        return IDLE_SHUTTLE;
      }
      const wasForward = shuttleRef.current.dir > 0 && playingRef.current;
      const next = nextShuttle(
        wasForward || shuttleRef.current.dir < 0 ? shuttleRef.current : IDLE_SHUTTLE,
        dir,
        SHUTTLE_MAX,
      );
      setShuttleBoth(next);
      if (dir > 0) {
        stopReverse();
        const { trim } = projectRef.current;
        if (!playingRef.current && playheadRef.current >= trim.end_ms - 30) seekTo(trim.start_ms);
        applyMediaRate();
        if (!playingRef.current) setPlayingBoth(true);
        return next;
      }
      if (playingRef.current) setPlayingBoth(false);
      runReverse();
      return next;
    },
    [applyMediaRate, runReverse, seekTo, setPlayingBoth, setShuttleBoth, stopReverse],
  );

  const isMoving = useCallback(() => playingRef.current || shuttleRef.current.dir < 0, []);

  const beginHold = useCallback(
    (source: HoldSource) => {
      if (holdRef.current.active) return;
      holdRef.current = { active: true, wasPlaying: playingRef.current, source };
      setHoldFast(true);
      applyMediaRate();
      if (!playingRef.current) setPlayingBoth(true);
    },
    [applyMediaRate, setPlayingBoth],
  );

  const endHold = useCallback(() => {
    const h = holdRef.current;
    if (!h.active) return;
    holdRef.current = IDLE_HOLD;
    setHoldFast(false);
    applyMediaRate();
    setPlayingBoth(h.wasPlaying);
  }, [applyMediaRate, setPlayingBoth]);

  const holdSource = useCallback(() => holdRef.current.source, []);

  const setVolumeBoth = useCallback(
    (v: number, unmute = true) => {
      const nv = Math.max(0, Math.min(1, Math.round(v * 100) / 100));
      volumeRef.current = nv;
      setVolume(nv);
      if (unmute && mutedRef.current) {
        mutedRef.current = false;
        setMuted(false);
      }
      applyMediaRate();
      return nv;
    },
    [applyMediaRate],
  );

  const currentVolume = useCallback(() => volumeRef.current, []);

  const toggleMute = useCallback(() => {
    mutedRef.current = !mutedRef.current;
    setMuted(mutedRef.current);
    applyMediaRate();
    flashOsd(mutedRef.current ? "Muted" : `Volume ${Math.round(volumeRef.current * 100)}%`);
  }, [applyMediaRate, flashOsd]);

  const toggleFullscreen = useCallback(() => {
    const el = stageRef.current;
    if (!el) return;
    if (document.fullscreenElement) void document.exitFullscreen().catch(() => undefined);
    else void el.requestFullscreen?.().catch(() => undefined);
  }, []);

  const togglePip = useCallback(async () => {
    const pv = pipVideoRef.current;
    const canvas = canvasRef.current;
    if (!pv || !canvas || !document.pictureInPictureEnabled) {
      flashOsd("Picture in picture isn’t available here");
      return;
    }
    try {
      if (document.pictureInPictureElement) {
        await document.exitPictureInPicture();
        return;
      }
      pv.srcObject = canvas.captureStream(60);
      await pv.play();
      await pv.requestPictureInPicture();
    } catch {
      flashOsd("Picture in picture isn’t available here");
    }
  }, [flashOsd]);

  const stopAtEnd = useCallback(
    (endMs: number) => {
      playheadRef.current = endMs;
      renderAt(endMs);
      syncUi(endMs);
      holdRef.current = IDLE_HOLD;
      setShuttleBoth(IDLE_SHUTTLE);
      setHoldFast(false);
      setPlayingBoth(false);
    },
    [renderAt, syncUi, setPlayingBoth, setShuttleBoth],
  );

  useEffect(() => {
    projectRef.current = project;
  }, [project]);

  useEffect(() => {
    mixActiveRef.current = Boolean(mixAudioSrc);
    aimRef.current = aimActive;
  }, [mixAudioSrc, aimActive]);

  useEffect(() => {
    syncUi(playheadRef.current);
  }, [syncUi]);

  useEffect(() => {
    if (playingRef.current) return;
    drawFrame(project, aimActive, playheadRef.current);
  }, [project, aimActive, drawFrame]);

  const syncWebcam = useCallback(() => {
    applyMediaRate();
    const ms = playheadRef.current;
    if (playingRef.current) {
      followWebcam(webcamVideoRef.current, projectRef.current.camera_sync, ms, playbackRate());
      return;
    }
    alignWebcam(webcamVideoRef.current, projectRef.current.camera_sync, ms, 0.001);
    renderAt(ms);
  }, [applyMediaRate, renderAt, playbackRate]);

  useEffect(() => {
    applyMediaRate();
    const vid = videoRef.current;
    const mix = mixAudioSrc ? mixAudioRef.current : null;
    const monitors = monitorVideosRef.current;
    if (!playing) {
      vid?.pause();
      mix?.pause();
      eachMonitor(monitors, projectRef.current, 0, (mv) => mv.pause());
      recordedWebcam(webcamVideoRef.current)?.pause();
      return;
    }
    const at = playheadRef.current;
    if (vid) {
      alignMedia(vid, at, 120);
      playQuietly(vid);
    }
    const curProj = projectRef.current;
    followWebcam(webcamVideoRef.current, curProj.camera_sync, at, playbackRate());
    if (mix) {
      syncMixAudio(at);
      playQuietly(mix);
    }
    playMonitorsInUse(monitors, projectRef.current, at, 120);
  }, [playing, mixAudioSrc, applyMediaRate, syncMixAudio, playbackRate]);

  useEffect(() => {
    if (!playing) {
      renderAt(playheadRef.current);
      return;
    }
    const vid = videoRef.current;
    let cancel: (() => void) | null = null;
    let last = performance.now();
    let cameraWaitsFor: number | null = null;
    const tick: FrameTick = (now, presentedMs) => {
      const p = projectRef.current;
      const segSpeed = speedAtSourceMs(playheadRef.current, p.trim);
      const rate = playbackRate(segSpeed);
      const vidEl = videoRef.current;
      if (vidEl && Math.abs(vidEl.playbackRate - rate) > 0.01) applyMediaRate(segSpeed);
      const { ms: next, jumped } = nextFrameMs(
        p,
        vidEl,
        playheadRef.current,
        now - last,
        rate,
        presentedMs,
      );
      last = now;
      if (jumped) cameraWaitsFor = next;
      else if (cameraWaitsFor !== null && screenShownMs(vidEl, presentedMs) > cameraWaitsFor)
        cameraWaitsFor = null;
      if (next >= p.trim.end_ms) {
        stopAtEnd(p.trim.end_ms);
        return;
      }
      playheadRef.current = next;
      syncMixAudio(next);
      playMonitorsInUse(monitorVideosRef.current, p, next, 150);
      followWebcam(
        webcamVideoRef.current,
        p.camera_sync,
        next,
        rate,
        cameraWaitsFor !== null || Boolean(vidEl?.seeking),
      );
      renderAt(next);
      syncUi(next);
      schedule();
    };
    function schedule() {
      cancel = scheduleFrame(videoRef.current, projectRef.current.demo_mode, tick);
    }
    const wake = () => {
      cancel?.();
      schedule();
    };
    schedule();
    vid?.addEventListener("pause", wake);
    vid?.addEventListener("ended", wake);
    vid?.addEventListener("seeking", wake);
    return () => {
      cancel?.();
      vid?.removeEventListener("pause", wake);
      vid?.removeEventListener("ended", wake);
      vid?.removeEventListener("seeking", wake);
    };
  }, [playing, renderAt, syncUi, syncMixAudio, stopAtEnd, playbackRate, applyMediaRate]);

  useEffect(() => {
    const wv = webcamVideoRef.current;
    if (playing || !wv) return;
    let cancel: (() => void) | null = null;
    const frame = () => {
      cancel = null;
      if (!(wv.srcObject instanceof MediaStream)) return;
      renderAt(playheadRef.current);
      cancel = onEveryCameraFrame(wv, frame);
    };
    const start = () => {
      if (!cancel) frame();
    };
    const stop = () => {
      cancel?.();
      cancel = null;
    };
    start();
    wv.addEventListener("playing", start);
    wv.addEventListener("emptied", stop);
    return () => {
      stop();
      wv.removeEventListener("playing", start);
      wv.removeEventListener("emptied", stop);
    };
  }, [playing, renderAt]);

  useEffect(() => stopReverse, [stopReverse]);

  const projectTrim = project.trim;
  useEffect(() => {
    applyMediaRate(speedAtSourceMs(playheadRef.current, projectTrim));
  }, [projectTrim, applyMediaRate]);

  useEffect(
    () =>
      onBackdropImageReady(() => {
        if (!playingRef.current) renderAt(playheadRef.current);
      }),
    [renderAt],
  );

  useEffect(() => {
    const pv = pipVideoRef.current;
    const onHide = () => persistPlayhead();
    const onLeavePip = () => releasePipStream(pv);
    window.addEventListener("pagehide", onHide);
    pv?.addEventListener("leavepictureinpicture", onLeavePip);
    return () => {
      window.removeEventListener("pagehide", onHide);
      pv?.removeEventListener("leavepictureinpicture", onLeavePip);
      persistPlayhead();
      const inPip = Boolean(pv) && document.pictureInPictureElement === pv;
      releasePipStream(pv);
      if (inPip) void document.exitPictureInPicture().catch(() => undefined);
    };
  }, [persistPlayhead]);

  const setFrameClock = useCallback(
    (on: boolean) => {
      frameClockRef.current = on;
      setFrameClockState(on);
      writeJsonPref(FRAME_CLOCK_KEY, on);
      syncUi(playheadRef.current);
    },
    [syncUi],
  );

  /** Holds the original recording on screen in place of the edit, for an A/B look. */
  const setCompare = useCallback(
    (on: boolean) => {
      if (compareRef.current === on) return;
      compareRef.current = on;
      setComparing(on);
      renderAt(playheadRef.current);
    },
    [renderAt],
  );

  const showSpinner = buffering.on;
  const markBuffering = buffering.arm;
  const clearBuffering = buffering.clear;

  return useMemo(
    () => ({
      playing,
      holdFast,
      volume,
      muted,
      osd,
      shuttleState,
      showSpinner,
      markBuffering,
      clearBuffering,
      frameClock,
      setFrameClock,
      comparing,
      setCompare,
      drawCountRef,
      projectRef,
      playheadRef,
      playingRef,
      aimRef,
      trackWidthRef,
      tlZoomRef,
      scrubRef,
      stageRef,
      canvasRef,
      videoRef,
      mixAudioRef,
      webcamVideoRef,
      pipVideoRef,
      monitorVideosRef,
      tlScrollRef,
      playheadElRef,
      overviewPlayheadElRef,
      timecodeElRef,
      chapterElRef,
      flashOsd,
      renderAt,
      syncUi,
      syncMixAudio,
      syncWebcam,
      setPlayingBoth,
      seekTo,
      togglePlay,
      stepFrames,
      shuttle,
      isMoving,
      applyMediaRate,
      setVoiceMute,
      setSourceSolo,
      outputRate,
      beginHold,
      endHold,
      holdSource,
      setVolumeBoth,
      currentVolume,
      toggleMute,
      toggleFullscreen,
      togglePip,
    }),
    [
      playing,
      holdFast,
      volume,
      muted,
      osd,
      shuttleState,
      showSpinner,
      markBuffering,
      clearBuffering,
      frameClock,
      setFrameClock,
      comparing,
      setCompare,
      flashOsd,
      renderAt,
      syncUi,
      syncMixAudio,
      syncWebcam,
      setPlayingBoth,
      seekTo,
      togglePlay,
      stepFrames,
      shuttle,
      isMoving,
      applyMediaRate,
      setVoiceMute,
      setSourceSolo,
      outputRate,
      beginHold,
      endHold,
      holdSource,
      setVolumeBoth,
      currentVolume,
      toggleMute,
      toggleFullscreen,
      togglePip,
    ],
  );
}

export type VideoPlayer = ReturnType<typeof useVideoPlayer>;
