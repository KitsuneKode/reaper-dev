export interface Revisioned {
  id: string;
  revision?: number;
}

export interface SaveOptions {
  keepalive: boolean;
  expectedRevision?: number;
}

export interface SaveQueueDeps<P extends Revisioned> {
  save: (project: P, opts: SaveOptions) => Promise<{ revision?: number }>;
  onSaved?: (id: string, revision: number | undefined, project: P) => void;
  onError?: (id: string, err: unknown) => void;
  debounceMs?: number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface SaveQueue<P extends Revisioned> {
  schedule: (project: P) => void;
  flush: (id: string, opts?: { keepalive?: boolean }) => Promise<number | undefined>;
  flushAll: (opts?: { keepalive?: boolean }) => Promise<void>;
  cancel: (id: string) => void;
  settle: (id: string) => Promise<void>;
  isDirty: (id: string) => boolean;
  dirtyIds: () => string[];
  revision: (id: string) => number | undefined;
  setRevision: (id: string, revision: number) => void;
}

export function createSaveQueue<P extends Revisioned>(deps: SaveQueueDeps<P>): SaveQueue<P> {
  const debounceMs = deps.debounceMs ?? 400;
  const setTimer = deps.setTimer ?? ((fn: () => void, ms: number) => globalThis.setTimeout(fn, ms));
  const clearTimer =
    deps.clearTimer ??
    ((h: unknown) => globalThis.clearTimeout(h as ReturnType<typeof setTimeout>));
  const pending = new Map<string, P>();
  const revisions = new Map<string, number>();
  const timers = new Map<string, unknown>();
  const runs = new Map<string, Promise<number | undefined>>();
  const keepalive = new Set<string>();

  const clearScheduled = (id: string) => {
    const t = timers.get(id);
    if (t !== undefined) clearTimer(t);
    timers.delete(id);
  };

  const saveLatest = async (id: string, project: P): Promise<void> => {
    try {
      const saved = await deps.save(project, {
        keepalive: keepalive.has(id),
        expectedRevision: revisions.get(id) ?? project.revision,
      });
      if (typeof saved.revision === "number") revisions.set(id, saved.revision);
      deps.onSaved?.(id, saved.revision, project);
    } catch (err) {
      if (!pending.has(id)) pending.set(id, project);
      throw err;
    }
  };

  const saveUntilClean = async (id: string): Promise<number | undefined> => {
    const project = pending.get(id);
    if (!project) return revisions.get(id);
    pending.delete(id);
    await saveLatest(id, project);
    return saveUntilClean(id);
  };

  const drain = async (id: string): Promise<number | undefined> => {
    try {
      return await saveUntilClean(id);
    } finally {
      runs.delete(id);
      keepalive.delete(id);
    }
  };

  const flush = (id: string, opts: { keepalive?: boolean } = {}): Promise<number | undefined> => {
    clearScheduled(id);
    if (opts.keepalive) keepalive.add(id);
    const running = runs.get(id);
    if (running) return running;
    if (!pending.has(id)) {
      keepalive.delete(id);
      return Promise.resolve(revisions.get(id));
    }
    const run = drain(id);
    runs.set(id, run);
    return run;
  };

  return {
    schedule(project) {
      pending.set(project.id, project);
      clearScheduled(project.id);
      timers.set(
        project.id,
        setTimer(() => {
          timers.delete(project.id);
          void flush(project.id).catch((err) => deps.onError?.(project.id, err));
        }, debounceMs),
      );
    },
    flush,
    async flushAll(opts = {}) {
      const ids = new Set([...pending.keys(), ...runs.keys()]);
      await Promise.all([...ids].map((id) => flush(id, opts).catch(() => undefined)));
    },
    cancel(id) {
      clearScheduled(id);
      pending.delete(id);
    },
    async settle(id) {
      await runs.get(id)?.catch(() => undefined);
    },
    isDirty: (id) => pending.has(id) || runs.has(id),
    dirtyIds: () => [...new Set([...pending.keys(), ...runs.keys()])],
    revision: (id) => revisions.get(id),
    setRevision(id, revision) {
      revisions.set(id, revision);
    },
  };
}
