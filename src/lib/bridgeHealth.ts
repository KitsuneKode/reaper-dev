/** How the Studio's link to the engine (reaper-bridge) stands. */
export interface BridgeHealth {
  /** `unknown` until the first answer; `down` after the engine stopped answering. */
  state: "unknown" | "up" | "down";
  /** Whether the engine has answered at least once since the Studio opened. */
  everUp: boolean;
  /** Reconnect attempts made since the engine went away. */
  attempt: number;
  /** When the next attempt runs (ms since the epoch), while down. */
  nextAt: number | null;
  /** True while an attempt is in flight. */
  probing: boolean;
}

export interface BridgeHealthDeps {
  /** Resolves when the engine answers, rejects (or times out) when it doesn't. */
  probe: () => Promise<unknown>;
  now?: () => number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (id: unknown) => void;
}

export const BACKOFF_BASE_MS = 1000;
export const BACKOFF_MAX_MS = 30_000;

/** What the Studio says while the engine is away, `now` being the time on screen. */
export function reconnectText(h: BridgeHealth, now: number): string {
  if (h.probing) return "Reconnecting to the engine…";
  if (h.nextAt === null) return "Lost the engine. Reconnecting…";
  const s = Math.max(1, Math.ceil((h.nextAt - now) / 1000));
  return `Lost the engine. Trying again in ${s} s`;
}

/** The wait before reconnect attempt `attempt` (0-based): 1 s, 2 s, 4 s … capped at 30 s. */
export function backoffMs(attempt: number): number {
  return Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * 2 ** Math.max(0, attempt));
}

export interface BridgeHealthStore {
  get: () => BridgeHealth;
  subscribe: (fn: () => void) => () => void;
  /** Called after every bridge call: it answered (`up`) or couldn't be reached (`down`). */
  report: (outcome: "up" | "down") => void;
  /** Tries now instead of waiting for the next attempt. */
  retryNow: () => void;
  /** Runs `fn` each time the engine comes back after being away. */
  onReconnect: (fn: () => void) => () => void;
  dispose: () => void;
}

const INITIAL: BridgeHealth = {
  state: "unknown",
  everUp: false,
  attempt: 0,
  nextAt: null,
  probing: false,
};

/**
 * Watches the engine. When a call can't reach it, the store says so and tries again with
 * backoff (1 s, 2 s, 4 s … 30 s) until it answers, then tells whoever asked so they can
 * reload what they show. Calls that answer while it waits end the wait at once.
 */
export function createBridgeHealth(deps: BridgeHealthDeps): BridgeHealthStore {
  const now = deps.now ?? (() => Date.now());
  const setTimer = deps.setTimer ?? ((fn, ms) => globalThis.setTimeout(fn, ms));
  const clearTimer =
    deps.clearTimer ?? ((id) => globalThis.clearTimeout(id as ReturnType<typeof setTimeout>));
  let health = INITIAL;
  let timer: unknown = null;
  let disposed = false;
  const listeners = new Set<() => void>();
  const reconnects = new Set<() => void>();

  const set = (next: Partial<BridgeHealth>) => {
    health = { ...health, ...next };
    for (const fn of listeners) fn();
  };

  const cancelTimer = () => {
    if (timer !== null) clearTimer(timer);
    timer = null;
  };

  const schedule = () => {
    cancelTimer();
    if (disposed) return;
    const wait = backoffMs(health.attempt);
    set({ nextAt: now() + wait });
    timer = setTimer(() => {
      timer = null;
      void attempt();
    }, wait);
  };

  const attempt = async () => {
    if (disposed || health.state !== "down" || health.probing) return;
    set({ probing: true, nextAt: null });
    try {
      await deps.probe();
      set({ probing: false });
      report("up");
    } catch {
      set({ probing: false, attempt: health.attempt + 1 });
      if (health.state === "down") schedule();
    }
  };

  const report = (outcome: "up" | "down") => {
    if (disposed) return;
    if (outcome === "up") {
      const wasDown = health.state === "down";
      if (health.state === "up") return;
      cancelTimer();
      set({ state: "up", everUp: true, attempt: 0, nextAt: null });
      if (wasDown) for (const fn of reconnects) fn();
      return;
    }
    if (health.state === "down") return;
    set({ state: "down", attempt: 0 });
    schedule();
  };

  return {
    get: () => health,
    subscribe: (fn) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    report,
    retryNow: () => {
      if (health.state !== "down") return;
      cancelTimer();
      void attempt();
    },
    onReconnect: (fn) => {
      reconnects.add(fn);
      return () => reconnects.delete(fn);
    },
    dispose: () => {
      disposed = true;
      cancelTimer();
      listeners.clear();
      reconnects.clear();
    },
  };
}
