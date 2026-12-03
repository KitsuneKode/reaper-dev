export const REAPER_IPC = {
  REAUTH: "reaper:reauth",
} as const;

export interface ReaperShellApi {
  readonly isDesktop: true;
  readonly platform: string;
  reauth(): Promise<boolean>;
}
