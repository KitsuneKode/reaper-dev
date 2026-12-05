import { type RefObject, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  analyzeVideoRemote,
  fetchCurrentWallpaper,
  pickImageFile,
  renderAudioMixRemote,
  transcribeVideoRemote,
} from "../../lib/bridge";
import { errorText } from "../../lib/dom";
import { DEMO_SILENCES } from "../../lib/presets";
import { buildSubtitles, type SubtitleFormat, subtitleEntries } from "../../lib/subtitles";
import {
  type CaptionCue,
  DEFAULT_AUDIO_MIX,
  type MixLoudness,
  type VideoProject,
} from "../../lib/types";
import type { EditorNote } from "./ExportControls";
import { uniqueCuts } from "./projectEdits";
import type { UpdateProject } from "./useVideoHistory";

interface TaskDeps {
  projectRef: RefObject<VideoProject>;
  updateProject: UpdateProject;
  showNote: (note: EditorNote) => void;
  bumpMix: () => void;
}

const DEMO_CAPTIONS: CaptionCue[] = [
  {
    id: "demo-cap-1",
    start_ms: 400,
    end_ms: 4200,
    text: "Reaper renders ten-bit demos with zero bloat",
    words: [
      { word: "Reaper", start_ms: 400, end_ms: 950 },
      { word: "renders", start_ms: 950, end_ms: 1550 },
      { word: "ten-bit", start_ms: 1550, end_ms: 2150 },
      { word: "demos", start_ms: 2150, end_ms: 2700 },
      { word: "with", start_ms: 2700, end_ms: 3100 },
      { word: "zero", start_ms: 3100, end_ms: 3650 },
      { word: "bloat", start_ms: 3650, end_ms: 4200 },
    ],
  },
  {
    id: "demo-cap-2",
    start_ms: 6800,
    end_ms: 10600,
    text: "Local AI captions stay completely private",
    words: [
      { word: "Local", start_ms: 6800, end_ms: 7400 },
      { word: "AI", start_ms: 7400, end_ms: 7850 },
      { word: "captions", start_ms: 7850, end_ms: 8600 },
      { word: "stay", start_ms: 8600, end_ms: 9100 },
      { word: "completely", start_ms: 9100, end_ms: 9900 },
      { word: "private", start_ms: 9900, end_ms: 10600 },
    ],
  },
];

const isRecorded = (p: VideoProject) => !p.demo_mode && Boolean(p.video_path);

export type TaskKind = "analyze" | "mix" | "transcribe";

const TASK_STOPPED: Record<TaskKind, string> = {
  analyze: "Stopped looking for pauses",
  mix: "Stopped the mix",
  transcribe: "Stopped making captions",
};

function wasCancelled(err: unknown, signal: AbortSignal): boolean {
  return signal.aborted || (err instanceof DOMException && err.name === "AbortError");
}

/** One cancellable run per kind of task; starting one again cancels the run before it. */
function useTaskRuns() {
  const runs = useRef<Partial<Record<TaskKind, AbortController>>>({});
  useEffect(() => {
    const current = runs.current;
    return () => {
      for (const c of Object.values(current)) c?.abort();
    };
  }, []);
  const begin = useCallback((kind: TaskKind) => {
    runs.current[kind]?.abort();
    const c = new AbortController();
    runs.current[kind] = c;
    return c.signal;
  }, []);
  const end = useCallback((kind: TaskKind, signal: AbortSignal) => {
    if (runs.current[kind]?.signal === signal) delete runs.current[kind];
  }, []);
  const cancel = useCallback((kind: TaskKind) => {
    runs.current[kind]?.abort();
  }, []);
  return { begin, end, cancel };
}

function subtitleFileName(p: VideoProject, format: SubtitleFormat): string {
  const stem = (p.title || p.id).replaceAll(/[^\w.-]+/g, "-").replaceAll(/^-+|-+$/g, "");
  return `${stem || "captions"}.${format}`;
}

function downloadText(filename: string, content: string, mime: string) {
  const url = URL.createObjectURL(new Blob([content], { type: mime }));
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.rel = "noopener";
  document.body.append(a);
  try {
    a.click();
  } finally {
    a.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
}

export function useVideoTasks({ projectRef, updateProject, showNote, bumpMix }: TaskDeps) {
  const [analyzing, setAnalyzing] = useState(false);
  const [mixing, setMixing] = useState(false);
  const [mixLoudness, setMixLoudness] = useState<{
    path: string | null;
    loudness: MixLoudness | null;
  } | null>(null);
  const [transcribing, setTranscribing] = useState(false);
  const [captionDraft, setCaptionDraft] = useState<{
    projectId: string;
    cues: CaptionCue[];
  } | null>(null);
  const [backdropBusy, setBackdropBusy] = useState<"wallpaper" | "image" | null>(null);
  const runs = useTaskRuns();
  const cancelTask = runs.cancel;

  const applyWallpaper = useCallback(async () => {
    setBackdropBusy("wallpaper");
    try {
      const wp = await fetchCurrentWallpaper();
      const backdrop = projectRef.current.backdrop;
      updateProject({
        backdrop: {
          ...backdrop,
          kind: "image",
          preset_id: "wallpaper",
          image_path: wp.path,
          image_blur: backdrop.image_blur ?? 0.35,
        },
      });
    } catch (err) {
      showNote({
        text: errorText(err, "Couldn’t read your wallpaper. Pick an image instead."),
        error: true,
      });
    } finally {
      setBackdropBusy(null);
    }
  }, [projectRef, showNote, updateProject]);

  const pickBackdropImage = useCallback(async () => {
    setBackdropBusy("image");
    try {
      const picked = await pickImageFile();
      if (picked.error) {
        showNote({ text: picked.error, error: true });
        return;
      }
      if (!picked.supported) {
        showNote({
          text: "No file picker is available. Install zenity or kdialog to choose an image.",
          error: true,
        });
        return;
      }
      if (!picked.path) return;
      const backdrop = projectRef.current.backdrop;
      updateProject({
        backdrop: {
          ...backdrop,
          kind: "image",
          preset_id: "custom-image",
          image_path: picked.path,
          image_blur: backdrop.image_blur ?? 0.25,
        },
      });
    } catch (err) {
      showNote({
        text: errorText(err, "Couldn’t open that image. Try a PNG or JPEG."),
        error: true,
      });
    } finally {
      setBackdropBusy(null);
    }
  }, [projectRef, showNote, updateProject]);

  const detectSilences = useCallback(async () => {
    const p = projectRef.current;
    if (!isRecorded(p)) {
      const cuts = DEMO_SILENCES.map(([a, b]): [number, number] => [a, b]);
      updateProject({ trim: { ...p.trim, cuts } });
      return;
    }
    setAnalyzing(true);
    const signal = runs.begin("analyze");
    try {
      const rep = await analyzeVideoRemote(p.id, false, { signal });
      if (projectRef.current.id !== p.id) return;
      const cur = projectRef.current;
      const cuts = uniqueCuts(rep.cuts.map((c): [number, number] => [c.start_ms, c.end_ms]));
      updateProject({
        trim: { ...cur.trim, cuts },
        chapters: cur.chapters?.length ? cur.chapters : rep.chapters,
      });
      if (cuts.length === 0) showNote({ text: "No pauses long enough to cut" });
    } catch (err) {
      if (wasCancelled(err, signal)) showNote({ text: TASK_STOPPED.analyze });
      else
        showNote({ text: errorText(err, "Couldn’t analyze the audio. Try again."), error: true });
    } finally {
      runs.end("analyze", signal);
      setAnalyzing(false);
    }
  }, [projectRef, runs, showNote, updateProject]);

  const masterMix = useCallback(async () => {
    const p = projectRef.current;
    if (!isRecorded(p)) {
      showNote({ text: "Studio Audio Mix applies to recorded clips." });
      return;
    }
    setMixing(true);
    const signal = runs.begin("mix");
    try {
      const res = await renderAudioMixRemote(p.id, p.audio_mix ?? DEFAULT_AUDIO_MIX, { signal });
      if (projectRef.current.id !== p.id) return;
      updateProject({
        preview_audio_path: res.preview_audio_path,
        ...(typeof res.revision === "number" ? { revision: res.revision } : {}),
      });
      bumpMix();
      setMixLoudness({ path: res.preview_audio_path, loudness: res.loudness ?? null });
      const lufs = typeof res.lufs === "number" ? ` · ${res.lufs.toFixed(1)} LUFS` : "";
      showNote({ text: `Studio audio mix ready${lufs}` });
    } catch (err) {
      if (wasCancelled(err, signal)) showNote({ text: TASK_STOPPED.mix });
      else showNote({ text: errorText(err, "Couldn’t mix the audio. Try again."), error: true });
    } finally {
      runs.end("mix", signal);
      setMixing(false);
    }
  }, [bumpMix, projectRef, runs, showNote, updateProject]);

  const generateCaptions = useCallback(async () => {
    const p = projectRef.current;
    const hasCaptions = (p.captions ?? []).length > 0;
    if (!isRecorded(p)) {
      if (hasCaptions) {
        setCaptionDraft({ projectId: p.id, cues: DEMO_CAPTIONS });
        return;
      }
      updateProject({ show_captions: true, captions: DEMO_CAPTIONS });
      showNote({ text: "Sample captions added" });
      return;
    }
    setTranscribing(true);
    const signal = runs.begin("transcribe");
    try {
      const res = await transcribeVideoRemote(p.id, { draft: hasCaptions, signal });
      if (projectRef.current.id !== p.id) return;
      if (hasCaptions) {
        setCaptionDraft({ projectId: p.id, cues: res.captions });
        return;
      }
      updateProject({
        captions: res.captions,
        show_captions: res.captions.length > 0,
        ...(typeof res.revision === "number" ? { revision: res.revision } : {}),
      });
      showNote({
        text:
          res.captions.length > 0
            ? `Generated ${res.captions.length} caption cues`
            : "No speech detected in audio",
      });
    } catch (err) {
      if (wasCancelled(err, signal)) showNote({ text: TASK_STOPPED.transcribe });
      else showNote({ text: errorText(err, "Couldn’t make captions. Try again."), error: true });
    } finally {
      runs.end("transcribe", signal);
      setTranscribing(false);
    }
  }, [projectRef, runs, showNote, updateProject]);

  const acceptCaptionDraft = useCallback(() => {
    if (!captionDraft || captionDraft.projectId !== projectRef.current.id) return;
    const before = (projectRef.current.captions ?? []).length;
    updateProject({ captions: captionDraft.cues, show_captions: true });
    setCaptionDraft(null);
    showNote({
      text: `Replaced ${before} captions with ${captionDraft.cues.length}. Undo brings the old ones back.`,
    });
  }, [captionDraft, projectRef, showNote, updateProject]);

  const discardCaptionDraft = useCallback(() => setCaptionDraft(null), []);

  const exportSubtitles = useCallback(
    (format: SubtitleFormat) => {
      const p = projectRef.current;
      const cues = p.captions ?? [];
      if (subtitleEntries(cues, p.trim).length === 0) {
        showNote({
          text: cues.length > 0 ? "Every caption sits inside a cut" : "No captions to export",
          error: true,
        });
        return;
      }
      try {
        downloadText(
          subtitleFileName(p, format),
          buildSubtitles(cues, p.trim, format),
          format === "vtt" ? "text/vtt;charset=utf-8" : "application/x-subrip;charset=utf-8",
        );
      } catch (err) {
        showNote({ text: errorText(err, "Couldn’t export the captions. Try again."), error: true });
      }
    },
    [projectRef, showNote],
  );

  return useMemo(
    () => ({
      analyzing,
      mixing,
      mixLoudness,
      transcribing,
      backdropBusy,
      detectSilences,
      masterMix,
      generateCaptions,
      captionDraft: captionDraft?.cues ?? null,
      acceptCaptionDraft,
      discardCaptionDraft,
      applyWallpaper,
      pickBackdropImage,
      exportSubtitles,
      cancelTask,
    }),
    [
      cancelTask,
      analyzing,
      mixing,
      mixLoudness,
      transcribing,
      backdropBusy,
      detectSilences,
      masterMix,
      generateCaptions,
      captionDraft,
      acceptCaptionDraft,
      discardCaptionDraft,
      applyWallpaper,
      pickBackdropImage,
      exportSubtitles,
    ],
  );
}

export type VideoTasks = ReturnType<typeof useVideoTasks>;
