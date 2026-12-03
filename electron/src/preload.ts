import { contextBridge, ipcRenderer } from "electron";
import { REAPER_IPC, type ReaperShellApi } from "./types";

const api: ReaperShellApi = Object.freeze({
  isDesktop: true,
  platform: process.platform,
  reauth: () => ipcRenderer.invoke<boolean>(REAPER_IPC.REAUTH),
});

contextBridge.exposeInMainWorld("reaperShell", api);
