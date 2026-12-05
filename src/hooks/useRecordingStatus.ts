import { useCallback, useEffect, useRef, useState } from "react";
import { fetchStatus } from "../lib/bridge";
import type { RecordingStatus } from "../lib/types";

const RECORDING_POLL_MS = 500;

export const IDLE_STATUS: RecordingStatus = {
  recording: false,
  paused: false,
  replay_active: false,
  elapsed_ms: 0,
  fps: 60,
  preset: "sharp",
};

export function useRecordingStatus() {
  const [status, setStatus] = useState<RecordingStatus>(IDLE_STATUS);
  const inFlight = useRef(false);
  const refresh = useCallback(() => {
    if (inFlight.current) return;
    inFlight.current = true;
    void fetchStatus()
      .then(setStatus)
      .finally(() => {
        inFlight.current = false;
      });
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  useEffect(() => {
    if (!status.recording) return;
    const t = window.setInterval(refresh, RECORDING_POLL_MS);
    return () => window.clearInterval(t);
  }, [status.recording, refresh]);

  return { status, setStatus, refresh };
}

export type RecordingState = ReturnType<typeof useRecordingStatus>;
