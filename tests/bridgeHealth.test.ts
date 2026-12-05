import { afterEach, describe, expect, test } from "bun:test";

import {
  BridgeOfflineError,
  BridgeTimeoutError,
  bridgeHealth,
  listProjectsRemote,
  renderAudioMixRemote,
} from "../src/lib/bridge";
import { backoffMs, createBridgeHealth, reconnectText } from "../src/lib/bridgeHealth";

function fakeClock() {
  let t = 1_000_000;
  let next = 1;
  const timers = new Map<number, { at: number; fn: () => void }>();
  return {
    now: () => t,
    setTimer: (fn: () => void, ms: number) => {
      const id = next++;
      timers.set(id, { at: t + ms, fn });
      return id;
    },
    clearTimer: (id: unknown) => {
      timers.delete(id as number);
    },
    pending: () => timers.size,
    async advance(ms: number) {
      t += ms;
      for (const [id, timer] of timers) {
        if (timer.at <= t) {
          timers.delete(id);
          timer.fn();
        }
      }
      await Promise.resolve();
      await Promise.resolve();
    },
  };
}

describe("backoff", () => {
  test("doubles from a second and stops at thirty", () => {
    expect([0, 1, 2, 3, 4, 5, 6, 10].map(backoffMs)).toEqual([
      1000, 2000, 4000, 8000, 16_000, 30_000, 30_000, 30_000,
    ]);
  });
});

describe("the bridge health store", () => {
  test("stays quiet until a call fails, then retries with growing waits", async () => {
    const clock = fakeClock();
    let up = false;
    let probes = 0;
    const h = createBridgeHealth({
      ...clock,
      probe: () => {
        probes++;
        return up ? Promise.resolve() : Promise.reject(new Error("down"));
      },
    });
    expect(h.get().state).toBe("unknown");
    h.report("up");
    expect(h.get()).toMatchObject({ state: "up", everUp: true });

    h.report("down");
    expect(h.get()).toMatchObject({ state: "down", attempt: 0, nextAt: clock.now() + 1000 });
    await clock.advance(1000);
    expect(probes).toBe(1);
    expect(h.get()).toMatchObject({ state: "down", attempt: 1, nextAt: clock.now() + 2000 });
    await clock.advance(2000);
    expect(probes).toBe(2);
    expect(h.get().nextAt).toBe(clock.now() + 4000);

    up = true;
    await clock.advance(4000);
    expect(probes).toBe(3);
    expect(h.get()).toMatchObject({ state: "up", attempt: 0, nextAt: null, probing: false });
    expect(clock.pending()).toBe(0);
  });

  test("a call that answers ends the wait and tells the listeners", async () => {
    const clock = fakeClock();
    const h = createBridgeHealth({ ...clock, probe: () => Promise.reject(new Error("down")) });
    let reconnects = 0;
    h.onReconnect(() => reconnects++);
    h.report("up");
    expect(reconnects).toBe(0);
    h.report("down");
    h.report("down");
    expect(clock.pending()).toBe(1);
    h.report("up");
    expect(reconnects).toBe(1);
    expect(clock.pending()).toBe(0);
    h.report("up");
    expect(reconnects).toBe(1);
  });

  test("retry now probes at once and never twice at the same time", async () => {
    const clock = fakeClock();
    let release: (() => void) | null = null;
    let probes = 0;
    const h = createBridgeHealth({
      ...clock,
      probe: () => {
        probes++;
        return new Promise<void>((resolve) => {
          release = resolve;
        });
      },
    });
    h.report("down");
    h.retryNow();
    h.retryNow();
    expect(probes).toBe(1);
    expect(h.get().probing).toBe(true);
    (release as (() => void) | null)?.();
    await clock.advance(0);
    expect(h.get().state).toBe("up");
  });

  test("dispose stops every timer", () => {
    const clock = fakeClock();
    const h = createBridgeHealth({ ...clock, probe: () => Promise.reject(new Error("down")) });
    h.report("down");
    h.dispose();
    expect(clock.pending()).toBe(0);
    h.report("down");
    expect(clock.pending()).toBe(0);
  });
});

describe("the banner", () => {
  const base = { state: "down", everUp: true, attempt: 2 } as const;

  test("counts down to the next attempt in whole seconds", () => {
    expect(reconnectText({ ...base, nextAt: 10_400, probing: false }, 8000)).toBe(
      "Lost the engine. Trying again in 3 s",
    );
    expect(reconnectText({ ...base, nextAt: 8000, probing: false }, 8500)).toBe(
      "Lost the engine. Trying again in 1 s",
    );
  });

  test("says so while it tries", () => {
    expect(reconnectText({ ...base, nextAt: null, probing: true }, 0)).toBe(
      "Reconnecting to the engine…",
    );
  });
});

/** A fetch that never answers, and rejects only when its signal aborts. */
function hangingFetch() {
  return ((_url: string, init?: RequestInit) =>
    new Promise((_resolve, reject) => {
      init?.signal?.addEventListener("abort", () => reject(init.signal?.reason), {
        once: true,
      });
    })) as typeof fetch;
}

describe("bridge calls", () => {
  const realFetch = globalThis.fetch;
  afterEach(() => {
    globalThis.fetch = realFetch;
    bridgeHealth.report("up");
  });

  test("a call that hangs gives up with a timeout the person can read", async () => {
    globalThis.fetch = hangingFetch();
    const err = await renderAudioMixRemote("p", {} as never, { timeoutMs: 20 }).catch(
      (e: unknown) => e,
    );
    expect(err).toBeInstanceOf(BridgeTimeoutError);
    expect((err as Error).message).toMatch(/took too long/);
  });

  test("a call the caller stops rejects as aborted, not as a timeout", async () => {
    globalThis.fetch = hangingFetch();
    const ctrl = new AbortController();
    const call = renderAudioMixRemote("p", {} as never, { signal: ctrl.signal });
    ctrl.abort();
    const err = await call.catch((e: unknown) => e);
    expect(err).not.toBeInstanceOf(BridgeTimeoutError);
    expect((err as DOMException).name).toBe("AbortError");
  });

  test("an engine that can't be reached marks the bridge down", async () => {
    bridgeHealth.report("up");
    globalThis.fetch = (() => Promise.reject(new TypeError("Failed to fetch"))) as never;
    const err = await listProjectsRemote().catch((e: unknown) => e);
    expect(err).toBeInstanceOf(BridgeOfflineError);
    expect(bridgeHealth.get().state).toBe("down");
  });

  test("an answer that isn't JSON (a dev server page) doesn't count as the engine", async () => {
    bridgeHealth.report("down");
    globalThis.fetch = (() =>
      Promise.resolve(
        new Response("<html></html>", { status: 404, headers: { "content-type": "text/html" } }),
      )) as never;
    await listProjectsRemote().catch(() => null);
    expect(bridgeHealth.get().state).toBe("down");
    globalThis.fetch = (() =>
      Promise.resolve(
        new Response("[]", { status: 200, headers: { "content-type": "application/json" } }),
      )) as never;
    expect(await listProjectsRemote()).toEqual([]);
    expect(bridgeHealth.get().state).toBe("up");
  });
});
