import { Crosshair, Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { SegmentedControl, SliderField, SwitchRow } from "../../../components/fields";
import { Hint } from "../../../components/hint";
import { formatTimecode } from "../../../lib/spring";
import type { CursorStyle, EasingStyle, TransitionStyle, ZoomKeyframe } from "../../../lib/types";
import { TRANSITION_LABEL, TRANSITIONS } from "../constants";
import { rulerLabel } from "../timeline";
import { type InspectorContext, InspectorGroup, InspNum } from "./InspectorGroup";
import { MasksPanel } from "./MasksPanel";

const CURSOR_STYLES: { value: CursorStyle; label: string }[] = [
  { value: "default", label: "Arrow" },
  { value: "pointer", label: "Hand" },
  { value: "ibeam", label: "I-Beam" },
  { value: "dot", label: "Dot" },
];

const EASINGS: { value: EasingStyle; label: string }[] = [
  { value: "quick", label: "Quick" },
  { value: "smooth", label: "Smooth" },
  { value: "mellow", label: "Mellow" },
];

const TRANSITION_OPTIONS = TRANSITIONS.map((v) => ({ value: v, label: TRANSITION_LABEL[v] }));

function ZoomRow({
  zoom,
  index,
  selected,
  onSelect,
}: {
  zoom: ZoomKeyframe;
  index: number;
  selected: boolean;
  onSelect: (z: ZoomKeyframe) => void;
}) {
  return (
    <li>
      <button
        type="button"
        className="insp-list-row"
        aria-pressed={selected}
        onClick={() => onSelect(zoom)}
      >
        <span className="insp-zoom-dot" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate">
          Zoom {index + 1}
          {zoom.auto && <span className="ink-3"> · auto</span>}
        </span>
        <InspNum>{rulerLabel(zoom.start_ms)}</InspNum>
        <InspNum strong>{zoom.scale.toFixed(1)}×</InspNum>
      </button>
    </li>
  );
}

function ZoomsGroup({ project, edits, selection }: InspectorContext) {
  return (
    <InspectorGroup
      title="Zooms"
      aside={
        <Hint label="Add zoom at playhead" keys={["Z"]}>
          <Button variant="ghost" size="sm" onClick={edits.addZoomAtPlayhead}>
            <Plus data-icon="inline-start" strokeWidth={2} />
            Add
          </Button>
        </Hint>
      }
    >
      {project.zooms.length > 0 ? (
        <ul className="insp-list">
          {project.zooms.map((z, i) => (
            <ZoomRow
              key={z.id}
              zoom={z}
              index={i}
              selected={z.id === selection.selectedId}
              onSelect={edits.selectZoom}
            />
          ))}
        </ul>
      ) : (
        <p className="insp-note">
          No zooms yet. Press <Kbd>Z</Kbd> at the playhead to punch in.
        </p>
      )}
    </InspectorGroup>
  );
}

function SelectedZoomGroup({ edits, selection }: InspectorContext) {
  const zoom = selection.selectedZoom;
  if (!zoom) return null;
  return (
    <InspectorGroup
      title="Selected zoom"
      aside={
        <InspNum>
          {formatTimecode(zoom.start_ms)} – {formatTimecode(zoom.end_ms)}
        </InspNum>
      }
    >
      <SliderField
        label="Depth"
        min={1.2}
        max={2.5}
        step={0.05}
        value={zoom.scale}
        onChange={(v) => edits.updateSelectedZoom({ scale: v })}
        format={(v) => `${v.toFixed(2)}×`}
      />
      <div className="sfield">
        <span className="sfield-label">Ease</span>
        <SegmentedControl<EasingStyle>
          label="Ease"
          full
          value={zoom.easing}
          onChange={(v) => edits.updateSelectedZoom({ easing: v })}
          options={EASINGS}
        />
      </div>
      <SwitchRow
        label="Follow cursor"
        hint="Glide gently to keep pointer in frame"
        checked={zoom.follow_cursor !== false}
        onChange={(v) => edits.updateSelectedZoom({ follow_cursor: v })}
      />
      <SwitchRow
        label="Instant zoom"
        hint="Snap immediately with no animated ramp"
        checked={Boolean(zoom.instant)}
        onChange={(v) => edits.updateSelectedZoom({ instant: v })}
      />
      <div className="flex gap-1.5">
        <Button
          variant="secondary"
          className="flex-1"
          aria-pressed={selection.aimMode}
          onClick={() => selection.setAimMode((a) => !a)}
        >
          <Crosshair data-icon="inline-start" strokeWidth={1.75} />
          {selection.aimMode ? "Done aiming" : "Set focus point"}
        </Button>
        <Hint label="Delete zoom" keys={["Del"]}>
          <Button
            variant="destructive"
            size="icon"
            aria-label="Delete zoom"
            onClick={edits.deleteSelectedZoom}
          >
            <Trash2 strokeWidth={1.75} />
          </Button>
        </Hint>
      </div>
    </InspectorGroup>
  );
}

function CursorGroup({ project, edits }: InspectorContext) {
  return (
    <InspectorGroup title="Cursor" aside={<InspNum>{project.cursor_scale.toFixed(2)}×</InspNum>}>
      <SwitchRow
        label="Smooth movement"
        checked={project.smooth_cursor}
        onChange={(v) => edits.updateProject({ smooth_cursor: v })}
      />
      <SwitchRow
        label="Click highlights"
        checked={project.click_ripples}
        onChange={(v) => edits.updateProject({ click_ripples: v })}
      />
      <SwitchRow
        label="Keystrokes"
        checked={project.show_keystrokes}
        onChange={(v) => edits.updateProject({ show_keystrokes: v })}
      />
      <SliderField
        label="Cursor size"
        min={0.8}
        max={2}
        step={0.05}
        value={project.cursor_scale}
        onChange={(v) => edits.updateProject({ cursor_scale: v })}
        format={(v) => `${v.toFixed(2)}×`}
      />
      <div className="sfield">
        <span className="sfield-label">Style</span>
        <SegmentedControl<CursorStyle>
          label="Cursor style"
          full
          size="sm"
          value={project.cursor_style ?? "default"}
          onChange={(v) => edits.updateProject({ cursor_style: v })}
          options={CURSOR_STYLES}
        />
      </div>
    </InspectorGroup>
  );
}

function TransitionGroup({ view, edits }: InspectorContext) {
  return (
    <InspectorGroup
      title="Clip transition"
      aside={<InspNum>{TRANSITION_LABEL[view.transition]}</InspNum>}
    >
      <SegmentedControl<TransitionStyle>
        label="Transition"
        full
        size="sm"
        value={view.transition}
        onChange={(v) => edits.updateProject({ transition: v })}
        options={TRANSITION_OPTIONS}
      />
    </InspectorGroup>
  );
}

export function MotionTab(ctx: InspectorContext) {
  return (
    <>
      <ZoomsGroup {...ctx} />
      <SelectedZoomGroup {...ctx} />
      <MasksPanel
        masks={ctx.project.masks ?? []}
        selectedMaskId={ctx.selectedMaskId}
        playheadMs={ctx.playheadMs}
        durationMs={ctx.project.duration_ms}
        onSelect={ctx.onSelectMask}
        onAddMask={ctx.onAddMask}
        onChangeMask={ctx.onChangeMask}
        onDeleteMask={ctx.onDeleteMask}
        onSeek={ctx.player.seekTo}
      />
      <CursorGroup {...ctx} />
      <TransitionGroup {...ctx} />
    </>
  );
}
