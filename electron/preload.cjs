// electron/src/preload.ts
var import_electron = require("electron");

// electron/src/types.ts
var REAPER_IPC = {
  REAUTH: "reaper:reauth"
};

// electron/src/preload.ts
var api = Object.freeze({
  isDesktop: true,
  platform: process.platform,
  reauth: () => import_electron.ipcRenderer.invoke(REAPER_IPC.REAUTH)
});
import_electron.contextBridge.exposeInMainWorld("reaperShell", api);
