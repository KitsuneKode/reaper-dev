import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { deleteVoiceOver, mediaUrl, uploadVoiceOver } from "../../lib/bridge";
import { overlayOwnsKeys } from "../../lib/keyScope";
import { asSentence, errorText } from "../../lib/dom";
import { browserTakeStore, type PendingTake, type TakeStore } from "../../lib/pendingTakes";
import type { FlushSave } from "../../lib/saveQueue";
import { sourceToOutputMs } from "../../lib/spring";
import type { AudioMixConfig, VoiceOverClip } from "../../lib/types";
import { saveTake } from "./takeSave";
import type { VideoEdits } from "./useVideoEdits";
import type { VideoPlayer } from "./useVideoPlayer";
import {
  activeTakes,
  audition,
  chooseTake,
  COUNT_IN,
  levelFromSamples,
  migrateTakes,
  MIN_TAKE_MS,
  type NewTake,
  removeTake,
  setTakeGain,
  setTakeTrim,
  voiceOverCursor,
  withTake,
} from "./voiceover";

export type VoiceOverPhase =
  | { kind: "idle" }
  | { kind: "arming" }
  | { kind: "count"; n: number }
  | { kind: "recording"; startMs: number }
  | { kind: "saving" };

const IDLE: VoiceOverPhase = { kind: "idle" };
const COUNT_STEP_MS = 700;
const STOP_GRACE_MS = 2000;
const MIMES = ["audio/webm;codecs=opus", "audio/ogg;codecs=opus", "audio/webm"];

/** One microphone stream and its analyser, owned from the permission prompt to the save. */
interface Session {
  stream: MediaStream;
  ctx: AudioContext;
  analyser: AnalyserNode;
  recorder: MediaRecorder | null;
  chunks: Blob[];
  stopped: Promise<void> | null;
  startMs: number;
  startedAt: number;
  raf: number;
  released: boolean;
  listeners: AbortController;
}

function pickMime(): string | undefined {
  if (typeof MediaRecorder === "undefined") return undefined;
  return MIMES.find((m) => MediaRecorder.isTypeSupported(m));
}

/** Resolves once the recorder has handed over its last chunk, even if it already stopped. */
function stopRecorder(s: Session): Promise<void> {
  const r = s.recorder;
  if (!r) return Promise.resolve();
  s.stopped ??= new Promise<void>((resolve) => {
    if (r.state === "inactive") {
      resolve();
      return;
    }
    const timer = window.setTimeout(resolve, STOP_GRACE_MS);
    r.addEventListener(
      "stop",
      () => {
        window.clearTimeout(timer);
        resolve();
      },
      { once: true },
    );
    try {
      r.stop();
    } catch {
      resolve();
    }
  });
  return s.stopped;
}

function release(s: Session) {
  if (s.released) return;
  s.released = true;
  cancelAnimationFrame(s.raf);
  s.listeners.abort();
  if (s.recorder && s.recorder.state !== "inactive") {
    try {
      s.recorder.stop();
    } catch {
      // already stopping
    }
  }
  for (const t of s.stream.getTracks()) t.stop();
  void s.ctx.close().catch(() => undefined);
}

async function measureMs(ctx: AudioContext, blob: Blob, wallMs: number): Promise<number> {
  try {
    const buffer = await ctx.decodeAudioData(await blob.arrayBuffer());
    const ms = buffer.duration * 1000;
    return Number.isFinite(ms) && ms > 0 && ms < wallMs + 1000 ? ms : wallMs;
  } catch {
    return wallMs;
  }
}

let sharedStore: TakeStore | null = null;
function takeStore(): TakeStore {
  sharedStore ??= browserTakeStore();
  return sharedStore;
}

export function useVoiceOver({
  projectId,
  player,
  edits,
  deviceId,
  onFlushSave,
}: {
  projectId: string;
  player: VideoPlayer;
  edits: VideoEdits;
  deviceId: string | null;
  onFlushSave?: FlushSave;
}) {
  const [phase, setPhase] = useState<VoiceOverPhase>(IDLE);
  const [level, setLevel] = useState(0);
  const [elapsed, setElapsed] = useState(0);
  const [analyser, setAnalyser] = useState<AnalyserNode | null>(null);
  const session = useRef<Session | null>(null);
  const armed = useRef(0);
  const mounted = useRef(true);
  const phaseRef = useRef<VoiceOverPhase>(IDLE);
  const moveTo = useCallback((next: VoiceOverPhase) => {
    phaseRef.current = next;
    if (mounted.current) setPhase(next);
  }, []);
  const projectRef = player.projectRef;
  const silenceVideo = player.setVoiceMute;

  const takesNow = useCallback((): VoiceOverClip[] => {
    const p = projectRef.current;
    return migrateTakes(p.audio_mix?.voiceovers, p.trim);
  }, [projectRef]);

  const mutate = useCallback(
    (fn: (clips: VoiceOverClip[]) => VoiceOverClip[]) =>
      edits.updateAudioMix({ voiceovers: fn(takesNow()) }),
    [edits, takesNow],
  );

  const hasTake = useCallback(
    (id: string) => (projectRef.current.audio_mix?.voiceovers ?? []).some((c) => c.id === id),
    [projectRef],
  );

  const commit = useCallback(
    (take: NewTake) => {
      const next = withTake(takesNow(), take, projectRef.current.trim);
      edits.updateAudioMix({ voiceovers: next.clips });
      if (next.replaced > 0) {
        toast("New take is active", {
          description: "The earlier take is kept — switch back from the take's menu.",
        });
      }
    },
    [edits, projectRef, takesNow],
  );

  const persistRef = useRef<(take: PendingTake) => Promise<void>>(async () => undefined);
  const saving = useRef(new Set<string>());

  const discard = useCallback(
    async (take: PendingTake) => {
      await takeStore().remove(take.id);
      if (projectRef.current.id === take.projectId && hasTake(take.id)) {
        mutate((clips) => removeTake(clips, take.id));
      } else if (take.path) {
        await deleteVoiceOver(take.projectId, take.path).catch(() => undefined);
      }
    },
    [hasTake, mutate, projectRef],
  );

  const offerRetry = useCallback(
    (take: PendingTake, err: unknown) => {
      toast.error(err ? "Couldn't save the voice-over" : "A voice-over wasn't saved", {
        id: `take-${take.id}`,
        description: err
          ? `${asSentence(errorText(err, "It didn’t reach the project"))} The take is kept on this device.`
          : "It was recorded but never reached the project. It is kept on this device.",
        duration: Number.POSITIVE_INFINITY,
        action: { label: "Retry", onClick: () => void persistRef.current(take) },
        cancel: { label: "Discard", onClick: () => void discard(take) },
      });
    },
    [discard],
  );

  const persist = useCallback(
    async (take: PendingTake) => {
      if (projectRef.current.id !== take.projectId) {
        toast("Open that recording to save its voice-over");
        return;
      }
      saving.current.add(take.id);
      try {
        await saveTake(take, {
          store: takeStore(),
          upload: uploadVoiceOver,
          hasTake,
          commit,
          flush: (id) => onFlushSave?.(id, { quiet: true }) ?? Promise.resolve(undefined),
        });
        toast.dismiss(`take-${take.id}`);
      } catch (err) {
        offerRetry(take, err);
      } finally {
        saving.current.delete(take.id);
      }
    },
    [commit, hasTake, offerRetry, onFlushSave, projectRef],
  );
  const offerRef = useRef(offerRetry);
  useEffect(() => {
    persistRef.current = persist;
    offerRef.current = offerRetry;
  }, [persist, offerRetry]);

  const finish = useCallback(
    async (keep: boolean) => {
      const s = session.current;
      if (!s) {
        armed.current += 1;
        if (phaseRef.current.kind === "arming") moveTo(IDLE);
        return;
      }
      session.current = null;
      const recorded = s.recorder !== null;
      await stopRecorder(s);
      const wallMs = performance.now() - s.startedAt;
      const blob = recorded
        ? new Blob(s.chunks, { type: s.recorder?.mimeType || "audio/webm" })
        : null;
      const worth = keep && blob !== null && blob.size > 0 && wallMs >= MIN_TAKE_MS;
      const lengthMs = worth ? await measureMs(s.ctx, blob, wallMs) : wallMs;
      release(s);
      if (mounted.current) {
        setAnalyser(null);
        setLevel(0);
      }
      if (recorded) {
        if (player.playingRef.current) player.togglePlay();
        silenceVideo(false);
      }
      if (!worth) {
        moveTo(IDLE);
        return;
      }
      moveTo({ kind: "saving" });
      await persist({
        id: `vo-${Date.now().toString(36)}`,
        projectId: projectRef.current.id,
        blob,
        start_ms: Math.round(s.startMs),
        duration_ms: Math.round(lengthMs),
        created: Date.now(),
      });
      moveTo(IDLE);
    },
    [moveTo, persist, player, projectRef, silenceVideo],
  );

  const begin = useCallback(async () => {
    if (phaseRef.current.kind !== "idle") return;
    const ticket = ++armed.current;
    moveTo({ kind: "arming" });
    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: false,
          autoGainControl: false,
          ...(deviceId ? { deviceId: { ideal: deviceId } } : {}),
        },
      });
    } catch {
      if (ticket !== armed.current) return;
      moveTo(IDLE);
      toast.error("Reaper can't hear your microphone", {
        description: "Allow microphone access, then try again.",
      });
      return;
    }
    if (ticket !== armed.current || !mounted.current) {
      for (const t of stream.getTracks()) t.stop();
      return;
    }
    const ctx = new AudioContext();
    const node = ctx.createAnalyser();
    node.fftSize = 1024;
    node.smoothingTimeConstant = 0.8;
    ctx.createMediaStreamSource(stream).connect(node);
    const s: Session = {
      stream,
      ctx,
      analyser: node,
      recorder: null,
      chunks: [],
      stopped: null,
      startMs: 0,
      startedAt: performance.now(),
      raf: 0,
      released: false,
      listeners: new AbortController(),
    };
    session.current = s;
    setAnalyser(node);
    const buf = new Float32Array(node.fftSize);
    const meter = () => {
      if (s.released) return;
      node.getFloatTimeDomainData(buf);
      setLevel(levelFromSamples(buf));
      s.raf = requestAnimationFrame(meter);
    };
    s.raf = requestAnimationFrame(meter);
    const lost = () => {
      if (session.current !== s) return;
      if (s.recorder) {
        toast("Your microphone went away", {
          description: "Reaper kept the take up to that point.",
        });
      }
      void finish(s.recorder !== null);
    };
    const { signal } = s.listeners;
    stream.getAudioTracks()[0]?.addEventListener("ended", lost, { signal });

    for (let n = COUNT_IN; n > 0; n -= 1) {
      moveTo({ kind: "count", n });
      await new Promise((r) => window.setTimeout(r, COUNT_STEP_MS));
      if (session.current !== s) return;
    }

    const mime = pickMime();
    let recorder: MediaRecorder;
    try {
      recorder = new MediaRecorder(stream, mime ? { mimeType: mime } : undefined);
    } catch (err) {
      toast.error("Reaper can't record from this microphone", {
        description: errorText(
          err,
          "The browser refused to record. Check the microphone in Settings.",
        ),
      });
      void finish(false);
      return;
    }
    s.recorder = recorder;
    const onData = (e: BlobEvent) => {
      if (e.data.size > 0) s.chunks.push(e.data);
    };
    recorder.addEventListener("dataavailable", onData, { signal });
    recorder.addEventListener("error", lost, { signal });
    silenceVideo(true);
    if (!player.playingRef.current) player.togglePlay();
    s.startMs = player.playheadRef.current;
    recorder.start(1000);
    s.startedAt = performance.now();
    setElapsed(0);
    moveTo({ kind: "recording", startMs: s.startMs });
  }, [deviceId, finish, moveTo, player, silenceVideo]);

  const toggle = useCallback(() => {
    const k = phaseRef.current.kind;
    if (k === "idle") void begin();
    else if (k === "arming" || k === "count") void finish(false);
    else if (k === "recording") void finish(true);
  }, [begin, finish]);

  const cancel = useCallback(() => {
    const k = phaseRef.current.kind;
    if (k === "arming" || k === "count" || k === "recording") void finish(false);
  }, [finish]);

  useEffect(() => {
    if (phase.kind !== "recording") return;
    const id = window.setInterval(() => {
      const s = session.current;
      if (s) setElapsed(performance.now() - s.startedAt);
    }, 100);
    return () => window.clearInterval(id);
  }, [phase.kind]);

  useEffect(() => {
    if (phase.kind !== "recording") return;
    const { trim } = projectRef.current;
    const id = window.setInterval(() => {
      if (player.playheadRef.current >= trim.end_ms - 30) void finish(true);
    }, 120);
    return () => window.clearInterval(id);
  }, [phase.kind, player.playheadRef, projectRef, finish]);

  useEffect(() => {
    if (phase.kind === "idle" || phase.kind === "saving") return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || overlayOwnsKeys()) return;
      e.preventDefault();
      e.stopPropagation();
      cancel();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [phase.kind, cancel]);

  useEffect(() => {
    let live = true;
    void takeStore()
      .list(projectId)
      .then((takes) => {
        if (!live) return;
        const idle = takes.filter((t) => !saving.current.has(t.id));
        const saved = idle.filter((t) => hasTake(t.id));
        for (const take of idle) if (!hasTake(take.id)) offerRef.current(take, null);
        return Promise.all(saved.map((t) => takeStore().remove(t.id)));
      })
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [projectId, hasTake]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      armed.current += 1;
      const s = session.current;
      session.current = null;
      if (s) release(s);
    };
  }, []);

  const remove = useCallback((id: string) => mutate((c) => removeTake(c, id)), [mutate]);
  const choose = useCallback((id: string) => mutate((c) => chooseTake(c, id)), [mutate]);
  const setGain = useCallback(
    (id: string, gain: number) => mutate((c) => setTakeGain(c, id, gain)),
    [mutate],
  );
  const trimTake = useCallback(
    (id: string, next: VoiceOverClip) => mutate((c) => setTakeTrim(c, id, next)),
    [mutate],
  );
  const toggleTrack = useCallback(
    (which: "mute" | "solo") =>
      edits.updateAudioMix(audition(projectRef.current.audio_mix ?? {}, which)),
    [edits, projectRef],
  );

  return {
    phase,
    level,
    elapsed,
    analyser,
    toggle,
    cancel,
    remove,
    choose,
    setGain,
    trimTake,
    toggleTrack,
  };
}

export type VoiceOver = ReturnType<typeof useVoiceOver>;

export function useVoiceOverPlayback(
  clips: VoiceOverClip[],
  player: VideoPlayer,
  active: boolean,
  track: Pick<AudioMixConfig, "voiceover_mute" | "voiceover_solo">,
) {
  const els = useRef(new Map<string, HTMLAudioElement>());
  const playing = useMemo(() => activeTakes(clips), [clips]);
  const mute = Boolean(track.voiceover_mute);
  const solo = Boolean(track.voiceover_solo) && active;
  const { setSourceSolo } = player;

  useEffect(() => {
    setSourceSolo(solo);
    return () => setSourceSolo(false);
  }, [solo, setSourceSolo]);

  useEffect(() => {
    const map = els.current;
    const keep = new Set(playing.map((c) => c.id));
    for (const [id, el] of map) {
      if (!keep.has(id)) {
        el.pause();
        el.removeAttribute("src");
        map.delete(id);
      }
    }
    for (const c of playing) {
      if (map.has(c.id)) continue;
      const src = mediaUrl(c.path);
      if (!src) continue;
      const el = new Audio(src);
      el.preload = "auto";
      map.set(c.id, el);
    }
  }, [playing]);

  const { volume, muted } = player;
  useEffect(() => {
    const map = els.current;
    if (!active || mute || !player.playing || playing.length === 0) {
      for (const el of map.values()) el.pause();
      return;
    }
    let raf = 0;
    const tick = () => {
      const { trim } = player.projectRef.current;
      const outMs = sourceToOutputMs(player.playheadRef.current, trim);
      const rate = Math.max(0.25, Math.min(4, player.outputRate()));
      for (const c of playing) {
        const el = map.get(c.id);
        if (!el) continue;
        const at = voiceOverCursor(c, outMs, trim);
        if (at === null || c.gain <= 0) {
          if (!el.paused) el.pause();
          continue;
        }
        if (Math.abs(el.currentTime - at) > 0.15) el.currentTime = at;
        if (Math.abs(el.playbackRate - rate) > 0.01) el.playbackRate = rate;
        el.volume = Math.min(1, c.gain) * volume;
        el.muted = muted;
        if (el.paused) void el.play().catch(() => undefined);
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(raf);
      for (const el of map.values()) el.pause();
    };
  }, [active, mute, playing, player, volume, muted]);

  useEffect(
    () => () => {
      for (const el of els.current.values()) {
        el.pause();
        el.removeAttribute("src");
      }
      els.current.clear();
    },
    [],
  );
}
