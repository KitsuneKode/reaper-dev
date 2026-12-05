import { useSyncExternalStore } from "react";
import { bridgeHealth } from "../lib/bridge";
import type { BridgeHealth } from "../lib/bridgeHealth";

export function useBridgeHealth(): BridgeHealth {
  return useSyncExternalStore(bridgeHealth.subscribe, bridgeHealth.get, bridgeHealth.get);
}
