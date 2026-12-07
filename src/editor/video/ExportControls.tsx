import { Check, ChevronDown, Copy, FolderOpen, Upload, X } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Spinner } from "@/components/ui/spinner";
import { cn } from "@/lib/utils";
import { Hint } from "../../components/hint";
import type { EditorNote } from "../../hooks/useEditorNote";
import { useExportJobs } from "../../hooks/useExportJobs";
import { copyExportedFile, revealFolder, revealInFiles } from "../../lib/bridge";
import { errorText } from "../../lib/dom";
import { activeJobFor, type ExportJob, isActive, jobProgressLabel } from "../../lib/exportJobs";
import { exportQueue } from "../../lib/exportQueueInstance";
import { formatDuration, outputDurationMs } from "../../lib/spring";
import type { ExportPreset, VideoProject } from "../../lib/types";
import { effectiveWatermark, setWatermarkPreference } from "../../lib/watermark";
import {
  EXPORT_PRESETS,
  exportOptionsFor,
  formatById,
  type FormatId,
  type FormatPreset,
  isOverDuration,
} from "./constants";
import { FallbackConsentDialog } from "./FallbackConsentDialog";
import { exportSizeLabel } from "./formatInfo";
import { WatermarkToggle } from "./WatermarkToggle";

export type { EditorNote } from "../../hooks/useEditorNote";

interface ExportControlsProps {
  project: VideoProject;
  preset: ExportPreset;
  format: FormatPreset | null;
  canReveal?: boolean;
  onFormat?: (format: FormatPreset) => void;
  onWatermarkChange: (on: boolean) => void;
  onPresetChange: (preset: ExportPreset) => void;
  onNote: (note: EditorNote) => void;
}

const PRESET_SHORT: Record<ExportPreset, string> = {
  share: "H.264",
  sharp: "HEVC",
  showcase: "AV1",
  gif: "GIF",
};

interface QuickTarget {
  id: string;
  label: string;
  sub: string;
  formatId?: FormatId;
  preset: ExportPreset;
}

const QUICK_TARGETS: readonly QuickTarget[] = [
  { id: "x", label: "X", sub: "1080p60", formatId: "x", preset: "share" },
  { id: "youtube-4k", label: "4K", sub: "10-bit", formatId: "youtube-4k", preset: "sharp" },
  { id: "github", label: "GitHub", sub: "≤10 MB", formatId: "github", preset: "share" },
  { id: "gif", label: "GIF", sub: "Loop", preset: "gif" },
];

function buttonLabel(job: ExportJob | null): string {
  if (!job) return "Share";
  if (job.status === "queued") return "Queued";
  if (job.cancelling) return "Cancelling…";
  const pct = Math.round(job.percent ?? 0);
  if (job.stage === "audio" || job.stage === "gif" || job.stage === "finalizing")
    return jobProgressLabel(job);
  if (pct <= 0) return "Exporting";
  if (typeof job.etaMs === "number" && job.etaMs >= 1000)
    return `${pct}% · ${Math.ceil(job.etaMs / 1000)}s`;
  return `${pct}%`;
}

function latestFor(jobs: readonly ExportJob[], projectId: string): ExportJob | null {
  let latest: ExportJob | null = null;
  for (const j of jobs) {
    if (j.projectId !== projectId || isActive(j)) continue;
    if (!latest || (j.finishedAt ?? 0) > (latest.finishedAt ?? 0)) latest = j;
  }
  return latest;
}

function formatEstBytes(mb: number): string {
  if (mb >= 1000) return `~${(mb / 1000).toFixed(1)} GB`;
  return `~${mb < 10 ? mb.toFixed(1) : Math.round(mb)} MB`;
}

function estimateSizeLabel(
  outMs: number,
  preset: ExportPreset,
  format: FormatPreset | null,
): string | null {
  if (!Number.isFinite(outMs) || outMs <= 0) return null;
  const secs = outMs / 1000;
  if (preset === "gif") return formatEstBytes(Math.max(0.2, secs * 0.22));
  if (format?.maxSizeMb)
    return formatEstBytes(Math.min(format.maxSizeMb, Math.max(0.4, secs * 0.32)));
  const baseMbps =
    format?.bitrate != null
      ? format.bitrate / 1_000_000
      : preset === "sharp"
        ? 22
        : preset === "showcase"
          ? 14
          : 10;
  const codecFactor = preset === "sharp" ? 1.15 : preset === "showcase" ? 0.72 : 0.62;
  return formatEstBytes(Math.max(0.2, ((baseMbps * codecFactor) / 8) * secs));
}

function activeQuickTargetId(preset: ExportPreset, format: FormatPreset | null): string | null {
  if (preset === "gif") return "gif";
  if (format?.id === "x" && preset === "share") return "x";
  if (format?.id === "youtube-4k" && preset === "sharp") return "youtube-4k";
  if (format?.id === "github" && preset === "share") return "github";
  return null;
}

function isEditableTarget(el: EventTarget | null): boolean {
  if (!(el instanceof HTMLElement)) return false;
  return /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) || el.isContentEditable;
}

function ShareMicroDock({
  isGif,
  copied,
  canReveal,
  onCopy,
  onReveal,
  onDismiss,
}: {
  isGif: boolean;
  copied: boolean;
  canReveal: boolean;
  onCopy: () => void;
  onReveal: () => void;
  onDismiss: () => void;
}) {
  const copyLabel = copied ? "Copied" : isGif ? "Copy GIF" : "Copy MP4";
  return (
    <div className="share-micro-dock" role="status" aria-label="Latest export ready">
      <span className="share-micro-dot" aria-hidden="true" />
      <Hint label={`Copy exported ${isGif ? "GIF" : "video"} to clipboard`} side="bottom">
        <button type="button" className="share-micro-btn" onClick={onCopy}>
          {copied ? (
            <Check className="size-3 shrink-0 text-ok" strokeWidth={2} />
          ) : (
            <Copy className="size-3 shrink-0" strokeWidth={1.75} />
          )}
          <span>{copyLabel}</span>
        </button>
      </Hint>
      {canReveal && (
        <Hint label="Show exported file in folder" side="bottom">
          <button
            type="button"
            className="share-micro-icon"
            aria-label="Reveal exported file"
            onClick={onReveal}
          >
            <FolderOpen className="size-3" strokeWidth={1.75} />
          </button>
        </Hint>
      )}
      <button
        type="button"
        className="share-micro-icon"
        aria-label="Dismiss ready bar"
        onClick={onDismiss}
      >
        <X className="size-3" strokeWidth={1.75} />
      </button>
    </div>
  );
}

function ShareBudgetBadge({ format, over }: { format: FormatPreset | null; over: boolean }) {
  if (format?.maxDurationMs) {
    return (
      <span className={cn("share-budget tnum", over && "is-over")}>
        {over ? "Over limit" : `≤ ${formatDuration(format.maxDurationMs)}`}
      </span>
    );
  }
  if (format?.maxSizeMb) {
    return <span className="share-budget tnum">≤ {format.maxSizeMb} MB</span>;
  }
  return null;
}

function ShareDestPicker({
  format,
  activeTarget,
  disabled,
  onApplyTarget,
}: {
  format: FormatPreset | null;
  activeTarget: string | null;
  disabled: boolean;
  onApplyTarget: (target: QuickTarget) => void;
}) {
  return (
    <div className="share-section">
      <div className="share-section-head">
        <span>Quick destination</span>
        <span className="tnum">{format ? format.label : "Custom frame"}</span>
      </div>
      <div className="share-dest-grid" role="group" aria-label="Quick destination">
        {QUICK_TARGETS.map((t) => (
          <button
            key={t.id}
            type="button"
            disabled={disabled}
            aria-pressed={activeTarget === t.id}
            className="share-dest-chip"
            onClick={() => onApplyTarget(t)}
          >
            <span className="share-dest-name">{t.label}</span>
            <span className="share-dest-sub tnum">{t.sub}</span>
          </button>
        ))}
      </div>
    </div>
  );
}

function ShareCodecPicker({
  preset,
  disabled,
  onPresetChange,
}: {
  preset: ExportPreset;
  disabled: boolean;
  onPresetChange: (preset: ExportPreset) => void;
}) {
  const info = EXPORT_PRESETS.find((p) => p.value === preset) ?? EXPORT_PRESETS[0]!;
  return (
    <div className="share-section">
      <div className="share-section-head">
        <span>Codec</span>
        <Hint label={info.hint} side="top">
          <span className="truncate">{info.hint.split(" · ")[1] ?? info.label}</span>
        </Hint>
      </div>
      <div className="share-codec-rail" role="group" aria-label="Export codec">
        {EXPORT_PRESETS.map((p) => (
          <Hint key={p.value} label={p.hint} side="top">
            <button
              type="button"
              disabled={disabled}
              aria-pressed={preset === p.value}
              className="share-codec-btn"
              onClick={() => onPresetChange(p.value)}
            >
              {PRESET_SHORT[p.value]}
            </button>
          </Hint>
        ))}
      </div>
    </div>
  );
}

function ShareFooterActions({
  ctaText,
  exporting,
  isSample,
  copied,
  canReveal,
  hasLastExport,
  onExport,
  onCopy,
  onReveal,
}: {
  ctaText: string;
  exporting: boolean;
  isSample: boolean;
  copied: boolean;
  canReveal: boolean;
  hasLastExport: boolean;
  onExport: () => void;
  onCopy: () => void;
  onReveal: () => void;
}) {
  const showKbd = !exporting && !isSample;
  const revealHint = hasLastExport ? "Reveal exported file (O)" : "Open exports folder (O)";
  return (
    <div className="share-actions">
      <Button
        className="min-w-0 flex-1"
        disabled={exporting || isSample}
        aria-busy={exporting}
        onClick={onExport}
      >
        {exporting ? (
          <Spinner data-icon="inline-start" />
        ) : (
          <Upload data-icon="inline-start" strokeWidth={1.75} />
        )}
        <span className="tnum truncate">{ctaText}</span>
        {showKbd && (
          <kbd className="share-kbd is-on-solid" aria-hidden="true">
            ⌘E
          </kbd>
        )}
      </Button>
      {hasLastExport && !exporting && (
        <Hint label="Copy exported file (C)" side="bottom">
          <Button variant="secondary" size="icon" aria-label="Copy exported file" onClick={onCopy}>
            {copied ? <Check strokeWidth={1.9} /> : <Copy strokeWidth={1.75} />}
          </Button>
        </Hint>
      )}
      {canReveal && (
        <Hint label={revealHint} side="bottom">
          <Button
            variant="secondary"
            size="icon"
            aria-label="Reveal exports folder"
            onClick={onReveal}
          >
            <FolderOpen strokeWidth={1.75} />
          </Button>
        </Hint>
      )}
    </div>
  );
}

function ShareMenuSheet({
  project,
  preset,
  format,
  job,
  exporting,
  isSample,
  copied,
  canReveal,
  hasLastExport,
  hasFormatPicker,
  onApplyTarget,
  onPresetChange,
  onWatermarkChange,
  onExport,
  onCopy,
  onReveal,
}: {
  project: VideoProject;
  preset: ExportPreset;
  format: FormatPreset | null;
  job: ExportJob | null;
  exporting: boolean;
  isSample: boolean;
  copied: boolean;
  canReveal: boolean;
  hasLastExport: boolean;
  hasFormatPicker: boolean;
  onApplyTarget: (target: QuickTarget) => void;
  onPresetChange: (preset: ExportPreset) => void;
  onWatermarkChange: (on: boolean) => void;
  onExport: () => void;
  onCopy: () => void;
  onReveal: () => void;
}) {
  const outMs = outputDurationMs(project.trim);
  const over = isOverDuration(format, outMs);
  const estMb = estimateSizeLabel(outMs, preset, format);
  const specLine = [exportSizeLabel(project, preset, format), formatDuration(outMs), estMb]
    .filter(Boolean)
    .join(" · ");
  const ctaText = exporting
    ? buttonLabel(job)
    : isSample
      ? "Record a clip to export"
      : `Export ${preset === "gif" ? "GIF" : "MP4"}${estMb ? ` · ${estMb}` : ""}`;

  return (
    <div className="share-sheet">
      <div className="share-head">
        <div className="share-head-top">
          <Hint label={project.title || "Untitled"} side="top">
            <strong className="share-title">{project.title || "Untitled"}</strong>
          </Hint>
          <ShareBudgetBadge format={format} over={over} />
        </div>
        <span className="share-spec tnum">{specLine}</span>
      </div>

      {over && format && (
        <p className="share-warn" role="alert">
          {format.durationNote}
        </p>
      )}

      {hasFormatPicker && (
        <ShareDestPicker
          format={format}
          activeTarget={activeQuickTargetId(preset, format)}
          disabled={exporting}
          onApplyTarget={onApplyTarget}
        />
      )}

      <ShareCodecPicker preset={preset} disabled={exporting} onPresetChange={onPresetChange} />

      <div className="share-wm-wrap">
        <WatermarkToggle
          on={effectiveWatermark(project)}
          disabled={exporting}
          onChange={onWatermarkChange}
        />
        <kbd className="share-kbd" aria-hidden="true">
          W
        </kbd>
      </div>

      <ShareFooterActions
        ctaText={ctaText}
        exporting={exporting}
        isSample={isSample}
        copied={copied}
        canReveal={canReveal}
        hasLastExport={hasLastExport}
        onExport={onExport}
        onCopy={onCopy}
        onReveal={onReveal}
      />
    </div>
  );
}

function ShareTriggerContents({
  job,
  format,
  codecShort,
}: {
  job: ExportJob | null;
  format: FormatPreset | null;
  codecShort: string;
}) {
  const exporting = job !== null;
  return (
    <>
      {exporting ? (
        <Spinner data-icon="inline-start" />
      ) : (
        <Upload data-icon="inline-start" strokeWidth={1.75} />
      )}
      <span className="tnum">{buttonLabel(job)}</span>
      {!exporting && (
        <>
          <span className="share-trigger-meta ve-hide-sm tnum">
            {format && <span className="share-trigger-fmt">{format.label}</span>}
            {format && <span aria-hidden="true">·</span>}
            <span className="shrink-0">{codecShort}</span>
          </span>
          <ChevronDown className="share-trigger-chev" strokeWidth={1.9} />
        </>
      )}
    </>
  );
}

function useShareShortcuts({
  enabled,
  wmOn,
  canCopy,
  canReveal,
  onExport,
  onToggleWatermark,
  onCopy,
  onReveal,
}: {
  enabled: boolean;
  wmOn: boolean;
  canCopy: boolean;
  canReveal: boolean;
  onExport: () => void;
  onToggleWatermark: (next: boolean) => void;
  onCopy: () => void;
  onReveal: () => void;
}) {
  useEffect(() => {
    if (!enabled) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (isEditableTarget(e.target) || e.altKey || e.shiftKey) return;
      const key = e.key.toLowerCase();
      if ((e.metaKey || e.ctrlKey) && key === "e") {
        e.preventDefault();
        onExport();
      } else if (!e.metaKey && !e.ctrlKey && key === "w") {
        e.preventDefault();
        const next = !wmOn;
        setWatermarkPreference(next);
        onToggleWatermark(next);
      } else if (!e.metaKey && !e.ctrlKey && key === "c" && canCopy) {
        e.preventDefault();
        onCopy();
      } else if (!e.metaKey && !e.ctrlKey && key === "o" && canReveal) {
        e.preventDefault();
        onReveal();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [canCopy, canReveal, enabled, onCopy, onExport, onReveal, onToggleWatermark, wmOn]);
}

function useExportActions({
  project,
  preset,
  format,
  job,
  lastExportPath,
  onFormat,
  onPresetChange,
  onNote,
  onCloseMenu,
}: {
  project: VideoProject;
  preset: ExportPreset;
  format: FormatPreset | null;
  job: ExportJob | null;
  lastExportPath: string | null;
  onFormat?: (format: FormatPreset) => void;
  onPresetChange: (preset: ExportPreset) => void;
  onNote: (note: EditorNote) => void;
  onCloseMenu: () => void;
}) {
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!copied) return;
    const t = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(t);
  }, [copied]);

  const runExport = useCallback(() => {
    if (project.demo_mode || !project.video_path) {
      onNote({ text: "Sample projects can’t be exported. Record a clip first." });
      return;
    }
    onCloseMenu();
    void exportQueue()
      .enqueue({
        projectId: project.id,
        title: project.title,
        preset,
        options: exportOptionsFor(preset, project.fps, format, effectiveWatermark(project)),
      })
      .catch((err) =>
        onNote({ text: errorText(err, "Couldn’t start the export. Try again."), error: true }),
      );
  }, [format, onCloseMenu, onNote, preset, project]);

  const cancel = useCallback(() => {
    if (!job) return;
    void exportQueue()
      .cancel(job.id)
      .catch((err) =>
        onNote({ text: errorText(err, "Couldn’t cancel the export. Try again."), error: true }),
      );
  }, [job, onNote]);

  const copyLast = useCallback(async () => {
    if (!lastExportPath) return;
    try {
      await copyExportedFile(lastExportPath);
      setCopied(true);
      onNote({ text: "Copied the video. Paste it into any app." });
    } catch (err) {
      onNote({ text: errorText(err, "Couldn’t copy the file. Try again."), error: true });
    }
  }, [lastExportPath, onNote]);

  const reveal = useCallback(async () => {
    try {
      if (lastExportPath) await revealInFiles(lastExportPath);
      else await revealFolder("exports");
    } catch (err) {
      onNote({ text: errorText(err, "Couldn’t open the folder."), error: true });
    }
  }, [lastExportPath, onNote]);

  const applyTarget = useCallback(
    (target: QuickTarget) => {
      const next = target.formatId ? formatById(target.formatId) : null;
      if (next && onFormat) onFormat(next);
      onPresetChange(target.preset);
    },
    [onFormat, onPresetChange],
  );

  return { copied, runExport, cancel, copyLast, reveal, applyTarget };
}

function deriveExportState(
  jobs: readonly ExportJob[],
  project: VideoProject,
  preset: ExportPreset,
  format: FormatPreset | null,
  dismissedJobId: string | null,
) {
  const job = activeJobFor(jobs, project.id);
  const last = latestFor(jobs, project.id);
  const exporting = job !== null;
  const consent = last?.status === "needs-consent" && !last.noticeDismissed ? last : null;
  const lastExportPath = last?.status === "done" ? (last.outputPath ?? null) : null;
  const lastJobId = last?.status === "done" ? last.id : null;
  const lastIsGif = Boolean(
    last?.preset === "gif" || lastExportPath?.toLowerCase().endsWith(".gif"),
  );
  const codecShort = PRESET_SHORT[preset];
  const triggerAriaLabel = exporting
    ? `Export progress: ${buttonLabel(job)}`
    : `Share (${format ? `${format.label} ${codecShort}` : codecShort})`;
  return {
    job,
    exporting,
    consent,
    lastExportPath,
    lastJobId,
    lastIsGif,
    codecShort,
    triggerAriaLabel,
    isSample: Boolean(project.demo_mode || !project.video_path),
    showDock: Boolean(lastExportPath && !exporting && dismissedJobId !== lastJobId),
  };
}

function ExportConsentDialog({
  consent,
  onNote,
}: {
  consent: ExportJob | null;
  onNote: (note: EditorNote) => void;
}) {
  return (
    <FallbackConsentDialog
      gaps={consent?.gaps ?? null}
      onCancel={() => {
        if (consent) exportQueue().dismissNotice(consent.id);
      }}
      onConfirm={() => {
        if (!consent) return;
        void exportQueue()
          .retry(consent.id, true)
          .catch((err) =>
            onNote({
              text: errorText(err, "Couldn’t queue the export. Try again."),
              error: true,
            }),
          );
      }}
    />
  );
}

export function ExportControls({
  project,
  preset,
  format,
  canReveal = false,
  onFormat,
  onWatermarkChange,
  onPresetChange,
  onNote,
}: ExportControlsProps) {
  const jobs = useExportJobs();
  const [open, setOpen] = useState(false);
  const [dismissedJobId, setDismissedJobId] = useState<string | null>(null);
  const state = deriveExportState(jobs, project, preset, format, dismissedJobId);
  const closeMenu = useCallback(() => setOpen(false), [setOpen]);
  const actions = useExportActions({
    project,
    preset,
    format,
    job: state.job,
    lastExportPath: state.lastExportPath,
    onFormat,
    onPresetChange,
    onNote,
    onCloseMenu: closeMenu,
  });

  useShareShortcuts({
    enabled: open && !state.exporting,
    wmOn: effectiveWatermark(project),
    canCopy: Boolean(state.lastExportPath),
    canReveal,
    onExport: actions.runExport,
    onToggleWatermark: onWatermarkChange,
    onCopy: () => void actions.copyLast(),
    onReveal: () => void actions.reveal(),
  });

  return (
    <>
      {state.showDock && (
        <ShareMicroDock
          isGif={state.lastIsGif}
          copied={actions.copied}
          canReveal={canReveal}
          onCopy={() => void actions.copyLast()}
          onReveal={() => void actions.reveal()}
          onDismiss={() => setDismissedJobId(state.lastJobId)}
        />
      )}

      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={
            <Button
              className="ve-cta"
              aria-busy={state.exporting}
              aria-label={state.triggerAriaLabel}
            />
          }
        >
          <ShareTriggerContents job={state.job} format={format} codecShort={state.codecShort} />
        </PopoverTrigger>
        <PopoverContent align="end" sideOffset={8} className="w-80">
          <ShareMenuSheet
            project={project}
            preset={preset}
            format={format}
            job={state.job}
            exporting={state.exporting}
            isSample={state.isSample}
            copied={actions.copied}
            canReveal={canReveal}
            hasLastExport={Boolean(state.lastExportPath)}
            hasFormatPicker={Boolean(onFormat)}
            onApplyTarget={actions.applyTarget}
            onPresetChange={onPresetChange}
            onWatermarkChange={onWatermarkChange}
            onExport={actions.runExport}
            onCopy={() => void actions.copyLast()}
            onReveal={() => void actions.reveal()}
          />
        </PopoverContent>
      </Popover>

      <ExportConsentDialog consent={state.consent} onNote={onNote} />
      {state.exporting && (
        <Hint label="Cancel export" side="bottom">
          <Button
            variant="ghost"
            size="icon"
            aria-label="Cancel export"
            disabled={Boolean(state.job?.cancelling)}
            onClick={actions.cancel}
          >
            <X strokeWidth={1.75} />
          </Button>
        </Hint>
      )}
    </>
  );
}
