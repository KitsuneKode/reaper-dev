// electron/src/main.ts
import { app, BrowserWindow, ipcMain, shell } from "electron";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

// electron/src/types.ts
var REAPER_IPC = {
  REAUTH: "reaper:reauth"
};

// electron/src/main.ts
var __dirname2 = path.dirname(fileURLToPath(import.meta.url));
var DESKTOP_NAME = "io.github.kitsunekode.Reaper";
var BRIDGE_PORT = Number(process.env.REAPER_BRIDGE_PORT || "1421");
var BRIDGE_ORIGIN = `http://127.0.0.1:${BRIDGE_PORT}`;
var RUNTIME_DIR = path.join(process.env.XDG_RUNTIME_DIR || path.join(app.getPath("home"), ".local/share"), "reaper");
var TOKEN_FILE = path.join(RUNTIME_DIR, "bridge.token");
var PROJECT_ID_RE = /^[A-Za-z0-9_-]{1,96}$/;
app.commandLine.appendSwitch("ozone-platform-hint", "auto");
app.commandLine.appendSwitch("enable-features", "UseOzonePlatform,WaylandWindowDecorations,VaapiVideoDecodeLinuxGL,AcceleratedVideoDecodeLinuxGL,CanvasOopRasterization");
app.commandLine.appendSwitch("enable-gpu-rasterization");
app.commandLine.appendSwitch("enable-zero-copy");
app.commandLine.appendSwitch("ignore-gpu-blocklist");
if (typeof app.setDesktopName === "function") {
  app.setDesktopName(`${DESKTOP_NAME}.desktop`);
}
function parseProjectArg(argv) {
  for (let i = 0;i < argv.length; i++) {
    const arg = argv[i];
    const next = argv[i + 1];
    if (arg === "--project" && next) {
      const id = next.trim();
      if (PROJECT_ID_RE.test(id))
        return id;
    }
    if (arg?.startsWith("--project=")) {
      const id = arg.slice("--project=".length).trim();
      if (PROJECT_ID_RE.test(id))
        return id;
    }
  }
  return null;
}
function isBridgeUrl(candidate) {
  try {
    return new URL(candidate).origin === BRIDGE_ORIGIN;
  } catch {
    return false;
  }
}
function isExternalLink(url) {
  return url.startsWith("https://") || url.startsWith("http://") || url.startsWith("mailto:");
}
async function mintAuthCode() {
  const token = fs.readFileSync(TOKEN_FILE, "utf8").trim();
  const res = await fetch(`${BRIDGE_ORIGIN}/api/auth/code`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Reaper-Token": token
    },
    body: "{}"
  });
  if (!res.ok) {
    throw new Error(`bridge auth code failed (${res.status})`);
  }
  const data = await res.json();
  if (!data.code) {
    throw new Error("bridge returned empty auth code");
  }
  return data.code;
}
async function fetchOneTimeAuthUrl(projectId) {
  const code = await mintAuthCode();
  const params = new URLSearchParams({ code });
  if (projectId)
    params.set("project", projectId);
  return `${BRIDGE_ORIGIN}/?${params.toString()}`;
}
async function notifyBridgeOpenProject(projectId) {
  if (!projectId)
    return;
  try {
    const token = fs.readFileSync(TOKEN_FILE, "utf8").trim();
    await fetch(`${BRIDGE_ORIGIN}/api/studio/open`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Reaper-Token": token
      },
      body: JSON.stringify({ project_id: projectId })
    });
  } catch {}
}
var mainWindow = null;
async function createWindow(projectId) {
  const win = new BrowserWindow({
    width: 1380,
    height: 880,
    minWidth: 920,
    minHeight: 620,
    show: false,
    title: "Reaper Studio",
    backgroundColor: "#0e1014",
    autoHideMenuBar: true,
    webPreferences: {
      preload: path.join(__dirname2, "preload.cjs"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      spellcheck: false,
      backgroundThrottling: false
    }
  });
  win.webContents.session.setPermissionRequestHandler((_webContents, permission, callback) => {
    const allowed = permission === "media" || permission === "clipboard-sanitized-write";
    callback(allowed);
  });
  win.webContents.setWindowOpenHandler(({ url }) => {
    if (isExternalLink(url) && !isBridgeUrl(url)) {
      shell.openExternal(url);
    }
    return { action: "deny" };
  });
  win.webContents.on("will-navigate", (event, url) => {
    if (!isBridgeUrl(url)) {
      event.preventDefault();
      if (isExternalLink(url)) {
        shell.openExternal(url);
      }
    }
  });
  win.once("ready-to-show", () => {
    win.show();
  });
  win.on("closed", () => {
    if (mainWindow === win)
      mainWindow = null;
  });
  const url = await fetchOneTimeAuthUrl(projectId);
  await win.loadURL(url);
  mainWindow = win;
}
var gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  app.on("second-instance", (_event, argv) => {
    const projectId = parseProjectArg(argv);
    if (projectId) {
      notifyBridgeOpenProject(projectId);
    }
    if (mainWindow) {
      if (mainWindow.isMinimized())
        mainWindow.restore();
      mainWindow.focus();
    }
  });
  ipcMain.handle(REAPER_IPC.REAUTH, async (event) => {
    const senderUrl = event.senderFrame?.url ?? "";
    if (!isBridgeUrl(senderUrl))
      return false;
    try {
      const code = await mintAuthCode();
      const exchange = await fetch(`${BRIDGE_ORIGIN}/?code=${encodeURIComponent(code)}`, {
        redirect: "manual"
      });
      const setCookie = exchange.headers.get("set-cookie");
      if (!setCookie)
        return false;
      const match = /reaper_session=([^;]+)/.exec(setCookie);
      if (!match?.[1])
        return false;
      await event.sender.session.cookies.set({
        url: BRIDGE_ORIGIN,
        name: "reaper_session",
        value: match[1],
        httpOnly: true,
        sameSite: "strict",
        path: "/"
      });
      return true;
    } catch {
      return false;
    }
  });
  app.whenReady().then(async () => {
    try {
      await createWindow(parseProjectArg(process.argv));
    } catch (err) {
      console.error("reaper-studio-app: startup failed:", err);
      app.exit(1);
    }
  });
  app.on("window-all-closed", () => {
    app.quit();
  });
}
