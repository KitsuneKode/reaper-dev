import { ArrowLeft, Copy, Download, Redo2, ScanText, Undo2 } from "lucide-react";
import type { ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { BrandMark } from "../../components/Brand";
import { Hint } from "../../components/hint";
import { RevealButton } from "../../components/RevealButton";
import { revealPathOf } from "../../lib/files";
import { plural } from "../../lib/time";
import type { AnnotationTool, ScreenshotProject } from "../../lib/types";
import { ShotToolbar } from "./ShotToolbar";
import type { ShotExport, ShotTask } from "./useShotExport";
import type { ShotHistory } from "./useShotHistory";

interface ShotHeaderProps {
  project: ScreenshotProject;
  width: number;
  height: number;
  tool: AnnotationTool;
  onToolChange: (tool: AnnotationTool) => void;
  history: ShotHistory;
  output: ShotExport;
  canReveal: boolean;
  onTitle: (title: string) => void;
  onBack: () => void;
  onUndo: () => void;
  onRedo: () => void;
}

function TaskButton({
  task,
  busy,
  primary,
  label,
  hint,
  icon,
  unavailable,
  onClick,
}: {
  task: ShotTask;
  busy: ShotTask | null;
  primary?: boolean;
  label: string;
  hint?: string;
  unavailable?: string | null;
  icon: ReactNode;
  onClick: () => void;
}) {
  return (
    <Hint label={unavailable ?? hint ?? label} side="bottom">
      <Button
        variant={primary ? "default" : "secondary"}
        disabled={busy !== null || Boolean(unavailable)}
        aria-busy={busy === task}
        aria-label={label}
        onClick={onClick}
      >
        {busy === task ? <Spinner data-icon="inline-start" /> : icon}
        <span className="hidden sm:inline">{label}</span>
      </Button>
    </Hint>
  );
}

export function ShotHeader({
  project,
  width,
  height,
  tool,
  onToolChange,
  history,
  output,
  canReveal,
  onTitle,
  onBack,
  onUndo,
  onRedo,
}: ShotHeaderProps) {
  const marks = project.annotations.length;
  const unavailable = output.imageReady ? null : "Waiting for the original screenshot";
  const sourcePath = canReveal ? revealPathOf(project) : null;
  return (
    <header className="flex h-11 shrink-0 items-center justify-between gap-2 pl-1 pr-1 md:gap-3">
      <div className="flex min-w-0 flex-1 items-center gap-1.5 md:flex-initial md:gap-2">
        <Hint label="Library" side="bottom">
          <Button
            variant="ghost"
            size="icon"
            className="shrink-0"
            aria-label="Back to library"
            onClick={onBack}
          >
            <ArrowLeft strokeWidth={1.75} />
          </Button>
        </Hint>
        <BrandMark size={22} />
        <span className="ve-crumb ve-hide-sm ml-0.5">Screenshots</span>
        <span className="ve-crumb-sep ve-hide-sm" aria-hidden="true">
          /
        </span>
        <div className="flex min-w-0 flex-1 flex-col">
          <input
            aria-label="Title"
            value={project.title}
            placeholder="Untitled"
            onChange={(e) => onTitle(e.target.value)}
            className="w-full max-w-65 truncate rounded-sm border-0 bg-transparent px-1 text-sm font-medium outline-none hover:bg-well focus:bg-well"
            spellCheck={false}
          />
          <span className="truncate px-1 text-2xs ink-3 tnum">
            {width}×{height}
            {marks ? ` · ${plural(marks, "mark")}` : ""}
          </span>
        </div>
      </div>

      <div className="hidden lg:flex">
        <ShotToolbar tool={tool} onToolChange={onToolChange} />
      </div>

      <div className="flex shrink-0 items-center gap-1.5">
        <Hint label="Undo" keys={["Ctrl", "Z"]} side="bottom">
          <Button
            variant="ghost"
            size="icon"
            aria-label="Undo"
            disabled={!history.canUndo}
            onClick={onUndo}
          >
            <Undo2 strokeWidth={1.75} />
          </Button>
        </Hint>
        <Hint label="Redo" keys={["Ctrl", "Shift", "Z"]} side="bottom">
          <Button
            variant="ghost"
            size="icon"
            aria-label="Redo"
            disabled={!history.canRedo}
            onClick={onRedo}
          >
            <Redo2 strokeWidth={1.75} />
          </Button>
        </Hint>
        {sourcePath && (
          <RevealButton
            path={sourcePath}
            onError={(text) => output.flash({ text, error: true })}
            className="max-sm:hidden"
          />
        )}
        <TaskButton
          task="ocr"
          busy={output.busy}
          label="Text"
          hint={output.ocrOpen ? "Hide recognized text" : "Read & select text (OCR)"}
          icon={<ScanText data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />}
          unavailable={unavailable}
          onClick={() => void output.recognizeText()}
        />
        <TaskButton
          task="save"
          busy={output.busy}
          label="Save"
          hint="Save as PNG"
          icon={<Download data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />}
          unavailable={unavailable}
          onClick={() => void output.exportImage(false)}
        />
        <TaskButton
          task="copy"
          busy={output.busy}
          primary
          label="Copy"
          hint="Copy to clipboard"
          icon={<Copy data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />}
          unavailable={unavailable}
          onClick={() => void output.exportImage(true)}
        />
      </div>
    </header>
  );
}
