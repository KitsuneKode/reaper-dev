import { PlugZap } from "lucide-react";
import { AnimatePresence, m, useReducedMotion } from "motion/react";
import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { useBridgeHealth } from "../hooks/useBridgeHealth";
import { bridgeHealth } from "../lib/bridge";
import type { BridgeHealth } from "../lib/bridgeHealth";
import { SPRING_SNAPPY } from "../lib/motionTokens";

/** What the banner says while the engine is away. */
export function reconnectText(h: BridgeHealth, now: number): string {
  if (h.probing) return "Reconnecting to the engine…";
  if (h.nextAt === null) return "Lost the engine. Reconnecting…";
  const s = Math.max(1, Math.ceil((h.nextAt - now) / 1000));
  return `Lost the engine. Trying again in ${s} s`;
}

function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    const id = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(id);
  }, [active]);
  return now;
}

/**
 * Says so when the engine stops answering after it was up, counts down to the next
 * reconnect attempt, and offers to try now. It goes away by itself once the engine is back.
 */
export function ConnectionBanner() {
  const health = useBridgeHealth();
  const shown = health.everUp && health.state === "down";
  const now = useNow(shown);
  const reduce = useReducedMotion();
  return (
    <div className="pointer-events-none fixed inset-x-0 top-3 z-50 flex justify-center px-4">
      <AnimatePresence>
        {shown && (
          <m.div
            key="bridge-down"
            role="status"
            aria-live="polite"
            data-testid="connection-banner"
            className="pointer-events-auto flex items-center gap-3 rounded-full bg-popover py-1 pr-1 pl-3 text-sm text-popover-foreground shadow-pop ring-1 ring-line-strong"
            initial={reduce ? { opacity: 0 } : { opacity: 0, y: -8, scale: 0.98 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, transition: { duration: 0.12 } }}
            transition={SPRING_SNAPPY}
          >
            {health.probing ? (
              <Spinner className="size-4" />
            ) : (
              <PlugZap strokeWidth={1.75} className="size-4 text-ink-3" aria-hidden="true" />
            )}
            <span className="tnum">{reconnectText(health, now)}</span>
            <Button
              variant="secondary"
              size="sm"
              disabled={health.probing}
              onClick={() => bridgeHealth.retryNow()}
            >
              Retry now
            </Button>
          </m.div>
        )}
      </AnimatePresence>
    </div>
  );
}
