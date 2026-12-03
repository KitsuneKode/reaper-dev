import { useCallback, useEffect, useState } from "react";
import type { VideoProject } from "../../lib/types";
import { demoPeaks, loadFilmstrip, loadPeaks, videoSources } from "./media";

export function useVideoSources(project: VideoProject) {
  const [mixRev, setMixRev] = useState(0);
  const bumpMix = useCallback(() => setMixRev((r) => r + 1), []);
  return { ...videoSources(project, mixRev), bumpMix };
}

export function useVideoAssets(project: VideoProject, videoSrc: string | null, deferPeaks = false) {
  const { id, width, height, duration_ms: durationMs } = project;
  const demo = Boolean(project.demo_mode);
  const [peaks, setPeaks] = useState<number[] | null>(() => (demo ? demoPeaks(durationMs) : null));
  const [frames, setFrames] = useState<string[]>([]);

  useEffect(() => {
    if (demo || !videoSrc || deferPeaks) return;
    const ac = new AbortController();
    void loadPeaks(id, videoSrc, durationMs, ac.signal).then((p) => {
      if (!ac.signal.aborted && p) setPeaks(p);
    });
    return () => ac.abort();
  }, [id, videoSrc, demo, durationMs, deferPeaks]);

  useEffect(() => {
    const ac = new AbortController();
    const shape = { width, height, duration_ms: durationMs, demo_mode: demo };
    void loadFilmstrip(shape, videoSrc, ac.signal).then((out) => {
      if (!ac.signal.aborted && out.length > 0) setFrames(out);
    });
    return () => ac.abort();
  }, [videoSrc, demo, durationMs, width, height]);

  return { peaks, frames };
}
