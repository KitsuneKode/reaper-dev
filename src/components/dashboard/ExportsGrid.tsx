import {
  Copy,
  Film,
  FileText,
  FolderOpen,
  Image as ImageIcon,
  RefreshCw,
  Trash2,
} from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { useRevealInFiles } from "../../hooks/useRevealInFiles";
import { copyExportedFile, type ExportedFileEntry, exportFileUrl } from "../../lib/bridge";
import { Hint } from "../hint";
import { IconAction, RevealAction, SpaceHeading } from "./LibraryParts";
import type { ToastFn } from "./types";

interface ExportsGridProps {
  files: ExportedFileEntry[];
  total: number;
  exportsDir: string;
  canReveal: boolean;
  onRefresh: () => void;
  onDelete: (name: string) => void;
  onToast: ToastFn;
}

const VIDEO_EXTS = new Set(["mp4", "mov", "webm", "mkv"]);
const IMAGE_EXTS = new Set(["png", "jpg", "jpeg", "gif"]);

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${bytes} B`;
}

function formatModified(ms: number): string {
  if (!ms) return "";
  try {
    return new Date(ms).toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  } catch {
    return "";
  }
}

function ExportCard({
  file,
  canReveal,
  onDelete,
  onToast,
}: {
  file: ExportedFileEntry;
  canReveal: boolean;
  onDelete: () => void;
  onToast: ToastFn;
}) {
  const [playing, setPlaying] = useState(false);
  const url = exportFileUrl(file.name);
  const isVideo = VIDEO_EXTS.has(file.ext);
  const isImage = IMAGE_EXTS.has(file.ext);

  const handleCopy = () => {
    void copyExportedFile(file.path)
      .then(() => onToast(`Copied ${file.name} to clipboard`))
      .catch((err) =>
        onToast(err instanceof Error ? err.message : "Couldn't copy file", { error: true }),
      );
  };

  return (
    <li className="rec-card">
      <div className="rec-poster relative overflow-hidden">
        {isVideo ? (
          playing ? (
            <video
              ref={(el) => {
                if (el && el.paused) void el.play().catch(() => undefined);
              }}
              src={url}
              controls
              playsInline
              className="h-full w-full object-contain bg-black"
              onEnded={() => setPlaying(false)}
            />
          ) : (
            <button
              type="button"
              className="relative flex h-full w-full items-center justify-center bg-black"
              aria-label={`Play ${file.name}`}
              onClick={() => setPlaying(true)}
            >
              <video
                src={`${url}#t=0.2`}
                muted
                playsInline
                preload="metadata"
                className="h-full w-full object-cover"
              />
              <span className="poster-pill uppercase">{file.ext}</span>
              <span className="poster-pill is-right mono tnum">{formatBytes(file.size_bytes)}</span>
            </button>
          )
        ) : isImage ? (
          <div className="relative h-full w-full">
            <img src={url} alt={file.name} className="h-full w-full object-cover" loading="lazy" />
            <span className="poster-pill uppercase">{file.ext}</span>
            <span className="poster-pill is-right mono tnum">{formatBytes(file.size_bytes)}</span>
          </div>
        ) : (
          <div className="flex h-full w-full items-center justify-center text-muted-foreground">
            {file.ext === "srt" || file.ext === "vtt" ? (
              <FileText className="size-8" strokeWidth={1.5} />
            ) : isImage ? (
              <ImageIcon className="size-8" strokeWidth={1.5} />
            ) : (
              <Film className="size-8" strokeWidth={1.5} />
            )}
            <span className="poster-pill uppercase">{file.ext}</span>
            <span className="poster-pill is-right mono tnum">{formatBytes(file.size_bytes)}</span>
          </div>
        )}
      </div>
      <div className="card-meta">
        <Hint label={file.path}>
          <span className="card-title truncate">{file.name}</span>
        </Hint>
        <span className="card-sub tnum">
          {formatBytes(file.size_bytes)}
          {file.modified_ms ? ` · ${formatModified(file.modified_ms)}` : ""}
        </span>
        <div className="card-actions">
          <IconAction label="Copy file" onClick={handleCopy}>
            <Copy strokeWidth={1.75} />
          </IconAction>
          {canReveal && <RevealAction path={file.path} onToast={onToast} />}
          <IconAction label="Delete export" danger onClick={onDelete}>
            <Trash2 strokeWidth={1.75} />
          </IconAction>
        </div>
      </div>
    </li>
  );
}

export function ExportsGrid({
  files,
  total,
  exportsDir,
  canReveal,
  onRefresh,
  onDelete,
  onToast,
}: ExportsGridProps) {
  const { revealTarget, revealing } = useRevealInFiles((text) => onToast(text, { error: true }));
  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SpaceHeading
          count={files.length}
          total={total}
          noun="export"
          hint={exportsDir || "~/Videos/Reaper"}
        />
        <div className="mb-3 flex items-center gap-1.5">
          {canReveal && (
            <Button
              variant="secondary"
              size="sm"
              disabled={revealing}
              onClick={() => void revealTarget({ folder: "exports", path: files[0]?.path ?? null })}
            >
              <FolderOpen className="size-3.5" strokeWidth={1.75} />
              Open folder
            </Button>
          )}
          <Button variant="ghost" size="icon-sm" aria-label="Refresh exports" onClick={onRefresh}>
            <RefreshCw className="size-3.5" strokeWidth={1.75} />
          </Button>
        </div>
      </div>
      <ul className="rec-grid">
        {files.map((file) => (
          <ExportCard
            key={file.name}
            file={file}
            canReveal={canReveal}
            onDelete={() => onDelete(file.name)}
            onToast={onToast}
          />
        ))}
      </ul>
    </>
  );
}
