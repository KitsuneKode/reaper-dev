import { useSyncExternalStore } from "react";
import {
  fetchMediaPrepSnapshot,
  type MediaPrepProgress,
  type MediaPrepSnapshot,
  subscribeMediaPrep,
} from "../lib/bridge";

const listeners = new Set<() => void>();
let jobs: Record<string, MediaPrepProgress> = {};
let lastSeq = -1;
let unsubscribeSse: (() => void) | null = null;
let hydrated = false;

function emit() {
  for (const listener of listeners) {
    listener();
  }
}

function applySnapshot(snap: MediaPrepSnapshot) {
  if (snap.seq < lastSeq) return;
  lastSeq = snap.seq;
  jobs = snap.jobs ?? {};
  emit();
}

function startStore() {
  if (!hydrated) {
    hydrated = true;
    void fetchMediaPrepSnapshot().then((snap) => {
      if (snap.seq >= lastSeq) applySnapshot(snap);
    });
  }
  if (!unsubscribeSse) {
    unsubscribeSse = subscribeMediaPrep(applySnapshot);
  }
}

function stopStoreIfIdle() {
  if (listeners.size > 0) return;
  if (unsubscribeSse) {
    unsubscribeSse();
    unsubscribeSse = null;
  }
  hydrated = false;
  lastSeq = -1;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  startStore();
  return () => {
    listeners.delete(listener);
    stopStoreIfIdle();
  };
}

function getSnapshot(): Record<string, MediaPrepProgress> {
  return jobs;
}

export function useMediaPrep(projectId: string | null | undefined): MediaPrepProgress | null {
  const all = useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
  if (!projectId) return null;
  return all[projectId] ?? null;
}

export function formatPrepPhase(phase: string): string {
  switch (phase) {
    case "poster":
      return "Capturing preview";
    case "peaks":
      return "Analyzing audio";
    case "proxy":
      return "Preparing preview";
    case "tracks":
      return "Syncing displays";
    case "ready":
      return "Ready";
    case "error":
      return "Using master video";
    default:
      return "Preparing";
  }
}
