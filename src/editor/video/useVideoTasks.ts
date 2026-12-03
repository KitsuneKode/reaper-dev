import { type RefObject, useCallback, useMemo, useState } from "react";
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
import { type AudioLoudnessMetrics, DEFAULT_AUDIO_MIX, type VideoProject } from "../../lib/types";
import type { EditorNote } from "./ExportControls";
import { uniqueCuts } from "./projectEdits";

interface TaskDeps {
  projectRef: RefObject<VideoProject>;
  updateProject: (patch: Partial<VideoProject>) => void;
  showNote: (note: EditorNote) => void;
  bumpMix: () => void;
}

const isRecorded = (p: VideoProject) => !p.demo_mode && Boolean(p.video_path);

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
  const [transcribing, setTranscribing] = useState(false);
  const [backdropBusy, setBackdropBusy] = useState<"wallpaper" | "image" | null>(null);
  const [loudness, setLoudness] = useState<AudioLoudnessMetrics | null>(null);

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
      showNote({ text: errorText(err, "Couldn’t read your wallpaper"), error: true });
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
      showNote({ text: errorText(err, "Couldn’t open that image"), error: true });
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
    try {
      const rep = await analyzeVideoRemote(p.id, false);
      const cur = projectRef.current;
      const cuts = uniqueCuts(rep.cuts.map((c): [number, number] => [c.start_ms, c.end_ms]));
      updateProject({
        trim: { ...cur.trim, cuts },
        chapters: cur.chapters?.length ? cur.chapters : rep.chapters,
      });
      if (cuts.length === 0) showNote({ text: "No pauses long enough to cut" });
    } catch (err) {
      showNote({ text: errorText(err, "Couldn’t analyze the audio"), error: true });
    } finally {
      setAnalyzing(false);
    }
  }, [projectRef, showNote, updateProject]);

  const masterMix = useCallback(async () => {
    const p = projectRef.current;
    if (!isRecorded(p)) {
      showNote({ text: "Studio Audio Mix applies to recorded clips." });
      return;
    }
    setMixing(true);
    try {
      const res = await renderAudioMixRemote(p.id, p.audio_mix ?? DEFAULT_AUDIO_MIX);
      if (res.loudness) {
        setLoudness(res.loudness);
      } else if (typeof res.lufs === "number") {
        setLoudness({ integrated_lufs: res.lufs, true_peak_dbtp: -1.0 });
      }
      updateProject({
        preview_audio_path: res.preview_audio_path,
        ...(typeof res.revision === "number" ? { revision: res.revision } : {}),
      });
      bumpMix();
      const lufs = typeof res.lufs === "number" ? ` · ${res.lufs.toFixed(1)} LUFS` : "";
      showNote({ text: `Studio audio mix ready${lufs}` });
    } catch (err) {
      showNote({ text: errorText(err, "Audio mix failed"), error: true });
    } finally {
      setMixing(false);
    }
  }, [bumpMix, projectRef, showNote, updateProject]);

  const generateCaptions = useCallback(async () => {
    const p = projectRef.current;
    if (!isRecorded(p)) {
      updateProject({
        show_captions: true,
        captions: [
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
        ],
      });
      showNote({ text: "Sample captions added" });
      return;
    }
    setTranscribing(true);
    try {
      const res = await transcribeVideoRemote(p.id);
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
      showNote({ text: errorText(err, "Transcription failed"), error: true });
    } finally {
      setTranscribing(false);
    }
  }, [projectRef, showNote, updateProject]);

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
        showNote({ text: errorText(err, "Couldn’t export captions"), error: true });
      }
    },
    [projectRef, showNote],
  );

  return useMemo(
    () => ({
      analyzing,
      mixing,
      transcribing,
      backdropBusy,
      loudness,
      detectSilences,
      masterMix,
      generateCaptions,
      applyWallpaper,
      pickBackdropImage,
      exportSubtitles,
    }),
    [
      analyzing,
      mixing,
      transcribing,
      backdropBusy,
      loudness,
      detectSilences,
      masterMix,
      generateCaptions,
      applyWallpaper,
      pickBackdropImage,
      exportSubtitles,
    ],
  );
}

export type VideoTasks = ReturnType<typeof useVideoTasks>;
