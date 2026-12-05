import type { StopState } from "../../hooks/useCaptureActions";
import type { LibrarySpace } from "../../lib/files";
import type {
  CaptureCapabilities,
  CaptureSource,
  HyprWindow,
  ReaperProject,
  RecordingStatus,
  ThemeMode,
  ThemePref,
} from "../../lib/types";

export type Space = LibrarySpace;

export type ToastFn = (text: string, opts?: { error?: boolean }) => void;

export interface DashboardProps {
  projects: ReaperProject[];
  capabilities: CaptureCapabilities;
  status: RecordingStatus;
  busy: boolean;
  /** A stop in flight ("saving") or one that failed and can be retried. */
  stopState: StopState;
  windows: HyprWindow[];
  source: CaptureSource;
  selectedWindow: string | null;
  micEnabled: boolean;
  webcamEnabled: boolean;
  autoZoom: boolean;
  theme: ThemeMode;
  themePref: ThemePref;
  checkingEngine: boolean;
  lastExportPath: string | null;
  onThemeChange: (t: ThemeMode) => void;
  onThemePrefChange: (p: ThemePref) => void;
  onRetryEngine: () => void;
  onSourceChange: (s: CaptureSource) => void;
  onSelectWindow: (addr: string | null) => void;
  onToggleMic: () => void;
  onToggleWebcam: () => void;
  onToggleAutoZoom: () => void;
  onOpenProject: (id: string) => void;
  onDeleteProject: (id: string) => void;
  /** Deletes several at once, with one Undo. */
  onDeleteProjects: (ids: readonly string[]) => void;
  onRenameProject: (id: string, title: string) => void;
  onDuplicateProject: (id: string) => void;
  onUpdateProject: (p: ReaperProject) => void;
  onExportProject: (id: string) => void;
  onToast: ToastFn;
  onQuickScreenshot: () => void;
  onQuickRecord: () => void;
  onTogglePause: () => void;
  onStartReplay: (seconds: number) => void;
  onSaveReplay: () => void;
  onStopReplay: () => void;
  onOpenSampleVideo: () => void;
  onOpenSampleScreenshot: () => void;
}
