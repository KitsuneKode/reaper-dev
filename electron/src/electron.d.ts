declare module "node:fs" {
  export function readFileSync(path: string, encoding: "utf8"): string;
}

declare module "node:path" {
  export function dirname(p: string): string;
  export function join(...paths: string[]): string;
}

declare module "node:url" {
  export function fileURLToPath(url: string | URL): string;
}

declare const process: {
  readonly argv: readonly string[];
  readonly env: Record<string, string | undefined>;
  readonly platform: string;
};

declare module "electron" {
  export interface CommandLine {
    appendSwitch(switchName: string, value?: string): void;
  }

  export interface CookieDetails {
    url: string;
    name: string;
    value: string;
    httpOnly?: boolean;
    sameSite?: "unspecified" | "no_restriction" | "lax" | "strict";
    path?: string;
  }

  export interface Cookies {
    set(details: CookieDetails): Promise<void>;
  }

  export interface Session {
    readonly cookies: Cookies;
    setPermissionRequestHandler(
      handler: (
        webContents: WebContents,
        permission: string,
        callback: (permissionGranted: boolean) => void,
      ) => void,
    ): void;
  }

  export interface WebFrameMain {
    readonly url: string;
  }

  export interface WebContents {
    readonly session: Session;
    setWindowOpenHandler(handler: (details: { url: string }) => { action: "allow" | "deny" }): void;
    on(
      event: "will-navigate",
      listener: (event: { preventDefault(): void }, url: string) => void,
    ): void;
  }

  export interface BrowserWindowConstructorOptions {
    width?: number;
    height?: number;
    minWidth?: number;
    minHeight?: number;
    show?: boolean;
    title?: string;
    backgroundColor?: string;
    autoHideMenuBar?: boolean;
    webPreferences?: {
      preload?: string;
      contextIsolation?: boolean;
      nodeIntegration?: boolean;
      sandbox?: boolean;
      spellcheck?: boolean;
      backgroundThrottling?: boolean;
    };
  }

  export class BrowserWindow {
    readonly webContents: WebContents;
    constructor(options?: BrowserWindowConstructorOptions);
    once(event: "ready-to-show", listener: () => void): void;
    on(event: "closed", listener: () => void): void;
    show(): void;
    isMinimized(): boolean;
    restore(): void;
    focus(): void;
    loadURL(url: string): Promise<void>;
  }

  export interface IpcMainInvokeEvent {
    readonly sender: WebContents;
    readonly senderFrame: WebFrameMain | null;
  }

  export const ipcMain: {
    handle(
      channel: string,
      listener: (event: IpcMainInvokeEvent, ...args: unknown[]) => unknown,
    ): void;
  };

  export const ipcRenderer: {
    invoke<T = unknown>(channel: string, ...args: unknown[]): Promise<T>;
  };

  export const contextBridge: {
    exposeInMainWorld(apiKey: string, api: unknown): void;
  };

  export const shell: {
    openExternal(url: string): Promise<void>;
  };

  export const app: {
    readonly commandLine: CommandLine;
    getPath(name: "home" | "appData" | "userData" | "temp"): string;
    setDesktopName?: (desktopName: string) => void;
    requestSingleInstanceLock(): boolean;
    whenReady(): Promise<void>;
    quit(): void;
    exit(exitCode?: number): void;
    on(event: "second-instance", listener: (event: unknown, argv: string[]) => void): void;
    on(event: "window-all-closed", listener: () => void): void;
  };
}
