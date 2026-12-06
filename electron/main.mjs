import { app, BrowserWindow, ipcMain, shell } from "electron";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));

const DESKTOP_NAME = "io.github.kitsunekode.Reaper";
const BRIDGE_PORT = Number(process.env.REAPER_BRIDGE_PORT || "1421");
const BRIDGE_ORIGIN = `http://127.0.0.1:${BRIDGE_PORT}`;
const RUNTIME_DIR = path.join(
  process.env.XDG_RUNTIME_DIR || path.join(app.getPath("home"), ".local/share"),
  "reaper",
);
const TOKEN_FILE = path.join(RUNTIME_DIR, "bridge.token");

// Prefer native Wayland via Ozone with automatic fallback to XWayland
app.commandLine.appendSwitch("ozone-platform-hint", "auto");
// VA-API video decode is opt-in (REAPER_VAAPI_DECODE=1): on hybrid laptops the session's
// LIBVA_DRIVER_NAME often points at the NVIDIA shim and Chromium's blocklist is right.
const vaapiDecode = process.env.REAPER_VAAPI_DECODE === "1";
app.commandLine.appendSwitch(
  "enable-features",
  `UseOzonePlatform,WaylandWindowDecorations${vaapiDecode ? ",VaapiVideoDecodeLinuxGL" : ""}`,
);
app.commandLine.appendSwitch("disable-features", "HardwareMediaKeyHandling,MediaSessionService");
app.commandLine.appendSwitch("enable-gpu-rasterization");
app.commandLine.appendSwitch("enable-zero-copy");
if (vaapiDecode) app.commandLine.appendSwitch("ignore-gpu-blocklist");
if (typeof app.setDesktopName === "function") {
  app.setDesktopName(`${DESKTOP_NAME}.desktop`);
}

function parseProjectArg(argv) {
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--project" && argv[i + 1]) {
      const id = argv[i + 1].trim();
      if (/^[A-Za-z0-9_-]{1,96}$/.test(id)) return id;
    }
    if (argv[i]?.startsWith("--project=")) {
      const id = argv[i].slice("--project=".length).trim();
      if (/^[A-Za-z0-9_-]{1,96}$/.test(id)) return id;
    }
  }
  return null;
}

async function fetchOneTimeAuthUrl(projectId) {
  const token = fs.readFileSync(TOKEN_FILE, "utf8").trim();
  const res = await fetch(`${BRIDGE_ORIGIN}/api/auth/code`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Reaper-Token": token,
    },
    body: "{}",
  });
  if (!res.ok) {
    throw new Error(`bridge auth code failed (${res.status})`);
  }
  const data = await res.json();
  if (!data?.code) {
    throw new Error("bridge returned empty auth code");
  }
  const params = new URLSearchParams({ code: data.code });
  if (projectId) params.set("project", projectId);
  return `${BRIDGE_ORIGIN}/?${params.toString()}`;
}

async function notifyBridgeOpenProject(projectId) {
  if (!projectId) return;
  try {
    const token = fs.readFileSync(TOKEN_FILE, "utf8").trim();
    await fetch(`${BRIDGE_ORIGIN}/api/studio/open`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Reaper-Token": token,
      },
      body: JSON.stringify({ project_id: projectId }),
    });
  } catch {
    // Non-fatal: the renderer can still navigate via URL
  }
}

let mainWindow = null;

async function createWindow(projectId) {
  const win = new BrowserWindow({
    width: 1380,
    height: 880,
    minWidth: 920,
    minHeight: 620,
    show: false,
    title: "Reaper Studio",
    icon: path.join(__dirname, "icon.png"),
    backgroundColor: "#0e1014",
    autoHideMenuBar: true,
    webPreferences: {
      preload: path.join(__dirname, "preload.cjs"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      spellcheck: false,
      v8CacheOptions: "bypassHeatCheck",
    },
  });

  const isBridgeUrl = (candidate) => {
    try {
      return new URL(candidate).origin === BRIDGE_ORIGIN;
    } catch {
      return false;
    }
  };

  win.webContents.session.setPermissionRequestHandler((_webContents, permission, callback) => {
    const allowed = permission === "media" || permission === "clipboard-sanitized-write";
    callback(allowed);
  });

  win.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith("https://") || url.startsWith("http://") || url.startsWith("mailto:")) {
      if (!isBridgeUrl(url)) {
        void shell.openExternal(url);
      }
    }
    return { action: "deny" };
  });

  win.webContents.on("will-navigate", (event, url) => {
    if (!isBridgeUrl(url)) {
      event.preventDefault();
      if (url.startsWith("https://") || url.startsWith("http://") || url.startsWith("mailto:")) {
        void shell.openExternal(url);
      }
    }
  });

  win.once("ready-to-show", () => {
    win.show();
  });

  win.on("closed", () => {
    if (mainWindow === win) mainWindow = null;
  });

  const url = await fetchOneTimeAuthUrl(projectId);
  await win.loadURL(url);
  mainWindow = win;
}

const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  app.on("second-instance", (_event, argv) => {
    const projectId = parseProjectArg(argv);
    if (projectId) {
      void notifyBridgeOpenProject(projectId);
    }
    if (mainWindow) {
      if (mainWindow.isMinimized()) mainWindow.restore();
      mainWindow.focus();
    }
  });

  ipcMain.handle("reaper:reauth", async (event) => {
    const senderUrl = event.senderFrame?.url ?? "";
    try {
      if (new URL(senderUrl).origin !== BRIDGE_ORIGIN) return false;
    } catch {
      return false;
    }
    try {
      const token = fs.readFileSync(TOKEN_FILE, "utf8").trim();
      const res = await fetch(`${BRIDGE_ORIGIN}/api/auth/code`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Reaper-Token": token,
        },
        body: "{}",
      });
      if (!res.ok) return false;
      const data = await res.json();
      if (!data?.code) return false;
      const exchange = await fetch(`${BRIDGE_ORIGIN}/?code=${encodeURIComponent(data.code)}`, {
        redirect: "manual",
      });
      const setCookie = exchange.headers.get("set-cookie");
      if (!setCookie) return false;
      const match = /reaper_session=([^;]+)/.exec(setCookie);
      if (!match?.[1]) return false;
      await event.sender.session.cookies.set({
        url: BRIDGE_ORIGIN,
        name: "reaper_session",
        value: match[1],
        httpOnly: true,
        sameSite: "strict",
        path: "/",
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

  // Strict 0 MB promise: exit completely when the last Studio window closes.
  // Recordings, replay buffer, and exports live in the independent Rust bridge.
  app.on("window-all-closed", () => {
    app.quit();
  });
}
