import { ArrowLeft, PanelRightClose, PanelRightOpen, Redo2, Undo2 } from "lucide-react";
import { Separator } from "@/components/ui/separator";
import { Button } from "@/components/ui/button";
import { BrandMark } from "../../components/Brand";
import { Hint } from "../../components/hint";
import { JobsButton } from "../../components/ExportJobs";
import { RevealButton } from "../../components/RevealButton";
import { revealPathOf } from "../../lib/files";
import type { ExportPreset, VideoProject } from "../../lib/types";
import type { FormatPreset } from "./constants";
import { type EditorNote, ExportControls } from "./ExportControls";
import type { VideoHistory } from "./useVideoHistory";

interface VideoHeaderProps {
  project: VideoProject;
  history: VideoHistory;
  canReveal: boolean;
  exportPreset: ExportPreset;
  format: FormatPreset | null;
  onFormat: (format: FormatPreset) => void;
  onExportPresetChange: (preset: ExportPreset) => void;
  inspectorOpen: boolean;
  onToggleInspector: () => void;
  onBack: () => void;
  onNote: (note: EditorNote) => void;
}

export function VideoHeader({
  project,
  history,
  canReveal,
  exportPreset,
  format,
  onFormat,
  onExportPresetChange,
  inspectorOpen,
  onToggleInspector,
  onBack,
  onNote,
}: VideoHeaderProps) {
  const sourcePath = canReveal ? revealPathOf(project) : null;
  const onRevealError = (text: string) => onNote({ text, error: true });
  const inspectorLabel = inspectorOpen ? "Hide inspector" : "Show inspector";
  return (
    <header className="ve-header">
      <div className="ve-header-l">
        <Hint label="Library" side="bottom">
          <Button variant="ghost" size="icon" aria-label="Back to library" onClick={onBack}>
            <ArrowLeft strokeWidth={1.75} />
          </Button>
        </Hint>
        <BrandMark size={22} />
        <span className="ve-crumb ve-hide-sm">Recordings</span>
        <span className="ve-crumb-sep ve-hide-sm" aria-hidden="true">
          /
        </span>
        <input
          aria-label="Project title"
          value={project.title}
          placeholder="Untitled"
          onChange={(e) => history.updateProject({ title: e.target.value }, "title")}
          className="ve-title"
          spellCheck={false}
        />
      </div>
      <div className="ve-header-r">
        <div className="ve-hide-sm flex items-center">
          <Hint label="Undo" keys={["Ctrl", "Z"]} side="bottom">
            <Button
              variant="ghost"
              size="icon"
              aria-label="Undo"
              disabled={!history.canUndo}
              onClick={history.undo}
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
              onClick={history.redo}
            >
              <Redo2 strokeWidth={1.75} />
            </Button>
          </Hint>
          {sourcePath && <RevealButton path={sourcePath} onError={onRevealError} />}
        </div>
        <JobsButton />
        <Hint label={inspectorLabel} side="bottom">
          <Button
            variant="ghost"
            size="icon"
            className="ve-hide-compact"
            aria-label={inspectorLabel}
            aria-expanded={inspectorOpen}
            aria-controls="ve-inspector"
            onClick={onToggleInspector}
          >
            {inspectorOpen ? (
              <PanelRightClose strokeWidth={1.75} />
            ) : (
              <PanelRightOpen strokeWidth={1.75} />
            )}
          </Button>
        </Hint>
        <Separator orientation="vertical" className="ve-sep ve-hide-sm" />
        <span className="contents" data-tour="export">
          <ExportControls
            project={project}
            preset={exportPreset}
            format={format}
            canReveal={canReveal}
            onFormat={onFormat}
            onWatermarkChange={(watermark) => history.updateProject({ watermark })}
            onPresetChange={onExportPresetChange}
            onNote={onNote}
          />
        </span>
      </div>
    </header>
  );
}
