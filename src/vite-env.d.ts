/// <reference types="vite/client" />

import type { ReaperShellApi } from "../electron/src/types";

declare global {
  const __APP_VERSION__: string;
  interface Window {
    readonly reaperShell?: ReaperShellApi;
  }
}
