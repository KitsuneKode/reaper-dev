import { Image, Monitor, Plus, RotateCcw, Scissors, Sparkles, Trash2, Wand2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { SegmentedControl, SliderField, SwitchRow } from "../../../components/fields";
import { Hint } from "../../../components/hint";
import { fileName } from "../../../lib/files";
import { BACKDROP_PRESETS, backdropCss, backdropOf } from "../../../lib/presets";
import { safeInsets } from "../../../lib/format";
import { formatDuration, formatTimecode, outputDurationMs } from "../../../lib/spring";
import type { Reframe } from "../../../lib/types";
import {
  BYTES_PER_MB,
  estimateShareBytes,
  FORMAT_GROUPS,
  FORMAT_PRESETS,
  type FormatId,
  FRAME_ASPECTS,
  durationNote,
  isOverDuration,
  SPEEDS,
} from "../constants";
import { exportSizeLabel, followCrops, REFRAME_OPTIONS } from "../formatInfo";
import { spriteTileStyle } from "../media";
import { resetTrim } from "../projectEdits";
import { isTrimDirty, rulerLabel, silenceSummary } from "../timeline";
import { type InspectorContext, InspectorGroup, InspNum } from "./InspectorGroup";
import { HiddenRegionsGroup } from "./HiddenRegionsGroup";
import { StylePresetsGroup } from "./StylePresetsGroup";

const CLIP_THUMB_W = 76;
const CLIP_THUMB_H = (CLIP_THUMB_W * 9) / 16;

function ClipGroup({ project, filmstrip }: InspectorContext) {
  const clipName = project.demo_mode ? "Sample take" : fileName(project.video_path) || "Recording";
  const thumb = filmstrip
    ? spriteTileStyle(filmstrip, Math.floor(filmstrip.count / 3), CLIP_THUMB_W, CLIP_THUMB_H)
    : undefined;
  return (
    <InspectorGroup
      title="Clip"
      aside={<InspNum>{formatDuration(outputDurationMs(project.trim))} out</InspNum>}
    >
      <div className="insp-clip">
        <span className="insp-clip-thumb" style={thumb} />
        <span className="min-w-0">
          <Hint label={clipName}>
            <span className="block truncate text-xs ink-1">{clipName}</span>
          </Hint>
          <InspNum>
            {project.width}×{project.height} · {project.fps} fps ·{" "}
            {formatDuration(project.duration_ms)}
          </InspNum>
        </span>
      </div>
    </InspectorGroup>
  );
}

function BackdropGroup({ project, edits, tasks }: InspectorContext) {
  const { backdrop } = project;
  const loadingWp = tasks.backdropBusy === "wallpaper";
  const pickingImg = tasks.backdropBusy === "image";
  const label =
    backdrop.kind === "image"
      ? fileName(backdrop.image_path) || "Image"
      : (BACKDROP_PRESETS.find((b) => b.preset_id === backdrop.preset_id)?.label ?? "Custom");

  return (
    <InspectorGroup title="Backdrop" aside={<span className="insp-meta">{label}</span>}>
      <div className="insp-swatches" role="radiogroup" aria-label="Backdrop">
        {BACKDROP_PRESETS.map((b) => (
          <Hint key={b.preset_id} label={b.label}>
            <button
              type="button"
              role="radio"
              aria-checked={backdrop.kind !== "image" && backdrop.preset_id === b.preset_id}
              aria-label={b.label}
              className="swatch"
              style={{ background: backdropCss(b) }}
              onClick={() =>
                edits.updateProject({
                  backdrop: { ...backdropOf(b, backdrop.halftone), image_path: null },
                })
              }
            />
          </Hint>
        ))}
      </div>
      <div className="flex gap-1.5">
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          disabled={tasks.backdropBusy !== null}
          aria-busy={loadingWp}
          onClick={() => void tasks.applyWallpaper()}
        >
          {loadingWp ? (
            <Spinner data-icon="inline-start" />
          ) : (
            <Sparkles data-icon="inline-start" strokeWidth={1.75} />
          )}
          Wallpaper
        </Button>
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          disabled={tasks.backdropBusy !== null}
          aria-busy={pickingImg}
          onClick={() => void tasks.pickBackdropImage()}
        >
          {pickingImg ? (
            <Spinner data-icon="inline-start" />
          ) : (
            <Image data-icon="inline-start" strokeWidth={1.75} />
          )}
          Image…
        </Button>
      </div>
      {backdrop.kind === "image" && (
        <SliderField
          label="Backdrop blur"
          min={0}
          max={1}
          step={0.02}
          value={backdrop.image_blur ?? 0}
          onChange={(v) =>
            edits.updateProject({ backdrop: { ...backdrop, image_blur: v } }, "backdrop:image_blur")
          }
          format={(v) => `${Math.round(v * 100)}%`}
        />
      )}
      <SwitchRow
        label="Halftone texture"
        checked={Boolean(backdrop.halftone)}
        onChange={(v) => edits.updateProject({ backdrop: { ...backdrop, halftone: v } })}
      />
    </InspectorGroup>
  );
}

function FrameGroup({ project, view, edits }: InspectorContext) {
  const fitPct = Math.round((view.geo.frameW / view.geo.outW) * 100);
  return (
    <InspectorGroup
      title="Frame"
      aside={
        <InspNum>
          {view.geo.outW}×{view.geo.outH} · {fitPct}% fit
        </InspNum>
      }
    >
      <SegmentedControl
        label="Canvas aspect"
        full
        size="sm"
        value={project.frame.aspect}
        onChange={(aspect) => edits.updateFrame({ aspect })}
        options={FRAME_ASPECTS}
      />
      <SwitchRow
        label="Browser bar"
        checked={Boolean(project.frame.browser_bar)}
        onChange={(v) => edits.updateFrame({ browser_bar: v })}
      />
      <SliderField
        label="Padding"
        min={0}
        max={180}
        step={2}
        value={project.frame.padding}
        onChange={(v) => edits.updateFrame({ padding: v })}
        format={(v) => `${v}px`}
      />
      <SliderField
        label="Corners"
        min={0}
        max={48}
        value={project.frame.radius}
        onChange={(v) => edits.updateFrame({ radius: v })}
        format={(v) => `${v}px`}
      />
      <SliderField
        label="Shadow"
        min={0}
        max={1}
        step={0.01}
        value={project.frame.shadow}
        onChange={(v) => edits.updateFrame({ shadow: v })}
        format={(v) => `${Math.round(v * 100)}%`}
      />
      <SliderField
        label="3D zoom tilt"
        min={0}
        max={1}
        step={0.02}
        value={project.frame.tilt ?? 0}
        onChange={(v) => edits.updateFrame({ tilt: v })}
        format={(v) => `${Math.round(v * 100)}%`}
      />
      <div className="ve-stack">
        <span className="insp-meta">3D perspective</span>
        <div className="grid grid-cols-4 gap-1">
          {[
            { label: "Flat", pitch: 0, yaw: 0, roll: 0 },
            { label: "Almonk", pitch: 12, yaw: -14, roll: -2 },
            { label: "Hero", pitch: 8, yaw: 14, roll: 1 },
            { label: "Desk", pitch: 18, yaw: 0, roll: 0 },
          ].map((preset) => {
            const active =
              Math.round(project.frame.pitch ?? 0) === preset.pitch &&
              Math.round(project.frame.yaw ?? 0) === preset.yaw &&
              Math.round(project.frame.roll ?? 0) === preset.roll;
            return (
              <button
                key={preset.label}
                type="button"
                aria-pressed={active}
                onClick={() =>
                  edits.updateFrame({
                    pitch: preset.pitch,
                    yaw: preset.yaw,
                    roll: preset.roll,
                  })
                }
                className={
                  active
                    ? "h-6 rounded-md bg-accent/20 px-1.5 text-[11px] font-medium text-ink-1 inset-ring inset-ring-accent/60"
                    : "h-6 rounded-md bg-well px-1.5 text-[11px] font-medium text-ink-2 inset-ring inset-ring-line hover:text-ink-1"
                }
              >
                {preset.label}
              </button>
            );
          })}
        </div>
      </div>
      <SliderField
        label="Pitch (X)"
        min={-30}
        max={30}
        step={1}
        value={project.frame.pitch ?? 0}
        onChange={(v) => edits.updateFrame({ pitch: v })}
        format={(v) => `${Math.round(v)}°`}
      />
      <SliderField
        label="Yaw (Y)"
        min={-30}
        max={30}
        step={1}
        value={project.frame.yaw ?? 0}
        onChange={(v) => edits.updateFrame({ yaw: v })}
        format={(v) => `${Math.round(v)}°`}
      />
      <SliderField
        label="Roll (Z)"
        min={-15}
        max={15}
        step={1}
        value={project.frame.roll ?? 0}
        onChange={(v) => edits.updateFrame({ roll: v })}
        format={(v) => `${Math.round(v)}°`}
      />
    </InspectorGroup>
  );
}

function socialFitNote(durationMs: number, maxBytes: number, height: number, fps: number) {
  const bytes = estimateShareBytes(durationMs, height, fps);
  const mb = (bytes / BYTES_PER_MB).toFixed(1);
  return bytes <= maxBytes
    ? `About ${mb} MB, inside GitHub’s 10 MB limit.`
    : `About ${mb} MB at full quality. Export lowers the bitrate to aim for 10 MB; trim it under a minute to keep it sharp.`;
}

function FormatGroup({ project, format, onFormat, safeArea, onSafeArea, edits }: InspectorContext) {
  const out = outputDurationMs(project.trim);
  const note = durationNote(format, out);
  const over = isOverDuration(format, out);
  const crops = followCrops(project);
  return (
    <InspectorGroup
      title="Format"
      aside={format ? <InspNum>{exportSizeLabel(project, "share", format)}</InspNum> : undefined}
    >
      {FORMAT_GROUPS.map((g) => (
        <div key={g.value} className="ve-stack">
          <span className="insp-meta">{g.label}</span>
          <SegmentedControl<FormatId>
            label={`${g.label} formats`}
            variant="pill"
            size="xs"
            value={format?.group === g.value ? format.id : null}
            onChange={(id) => {
              const next = FORMAT_PRESETS.find((f) => f.id === id);
              if (next) onFormat(next);
            }}
            options={FORMAT_PRESETS.filter((f) => f.group === g.value).map((f) => ({
              value: f.id,
              label: f.label,
              hint: f.hint,
            }))}
          />
        </div>
      ))}
      {crops && (
        <SegmentedControl<Reframe>
          label="Framing"
          full
          size="sm"
          value={project.frame.reframe ?? "fit"}
          onChange={(reframe) => edits.updateFrame({ reframe })}
          options={REFRAME_OPTIONS}
        />
      )}
      {hasSafeArea(project) && (
        <SwitchRow label="Show safe area" checked={safeArea} onChange={onSafeArea} />
      )}
      {format?.maxBytes ? (
        <p className="insp-note tnum">
          {socialFitNote(out, format.maxBytes, format.height, format.fps)}
        </p>
      ) : note ? (
        <p className={over ? "insp-warn tnum" : "insp-note tnum"}>{note}</p>
      ) : (
        <p className="insp-note">Sets the canvas, framing, camera and export size in one click.</p>
      )}
    </InspectorGroup>
  );
}

function hasSafeArea(project: InspectorContext["project"]): boolean {
  return safeInsets(project.format) !== null && project.frame.aspect === "9:16";
}

export function DetectPausesButton({
  tasks,
  hasCuts,
}: {
  tasks: InspectorContext["tasks"];
  hasCuts: boolean;
}) {
  return (
    <Button
      variant="secondary"
      className="flex-1"
      aria-busy={tasks.analyzing}
      onClick={() => (tasks.analyzing ? tasks.cancelTask("analyze") : void tasks.detectSilences())}
    >
      {tasks.analyzing ? (
        <Spinner data-icon="inline-start" />
      ) : (
        <Wand2 data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />
      )}
      {tasks.analyzing ? "Listening… Stop" : hasCuts ? "Detect again" : "Detect pauses"}
    </Button>
  );
}

function InOutCell({
  label,
  ms,
  hint,
  shortcut,
  onClick,
}: {
  label: string;
  ms: number;
  hint: string;
  shortcut: string;
  onClick: () => void;
}) {
  return (
    <Hint label={hint} keys={[shortcut]}>
      <button type="button" className="insp-inout-cell pressable" onClick={onClick}>
        <span className="insp-inout-k">{label}</span>
        <span className="mono tnum">{formatTimecode(ms)}</span>
      </button>
    </Hint>
  );
}

function TrimGroup({ project, edits, tasks, player }: InspectorContext) {
  const { trim } = project;
  const ramps = trim.speed_ramps ?? [];
  const summary = silenceSummary(trim, Boolean(project.demo_mode));
  const addRamp = (speed: number) => edits.addSpeedRampAtPlayhead(speed);
  const removeRamp = (id: string) => edits.removeSpeedRamp(id);
  return (
    <InspectorGroup title="Trim & speed" aside={<InspNum>{trim.speed}×</InspNum>}>
      <SegmentedControl
        label="Playback speed"
        full
        value={trim.speed}
        onChange={(sp) => edits.updateProject({ trim: { ...trim, speed: sp } })}
        options={SPEEDS.map((v) => ({ value: v, label: <span className="tnum">{v}×</span> }))}
      />
      <div className="flex gap-1.5">
        <Button variant="secondary" size="sm" className="flex-1" onClick={() => addRamp(2)}>
          <Plus data-icon="inline-start" strokeWidth={1.75} />
          2× span
        </Button>
        <Button variant="secondary" size="sm" className="flex-1" onClick={() => addRamp(4)}>
          <Plus data-icon="inline-start" strokeWidth={1.75} />
          4× span
        </Button>
        <Button variant="secondary" size="sm" className="flex-1" onClick={edits.cutAtPlayhead}>
          <Scissors data-icon="inline-start" strokeWidth={1.75} />
          Cut
        </Button>
      </div>
      {ramps.length > 0 && (
        <ul className="insp-list">
          {ramps.map((r) => (
            <li key={r.id} className="flex items-center gap-1">
              <button
                type="button"
                className="insp-list-row flex-1"
                onClick={() => player.seekTo(r.start_ms)}
              >
                <InspNum strong>{r.speed}×</InspNum>
                <span className="min-w-0 flex-1 truncate tnum">
                  {formatTimecode(r.start_ms)} – {formatTimecode(r.end_ms)}
                </span>
              </button>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove ${r.speed}× ramp`}
                onClick={() => removeRamp(r.id)}
              >
                <Trash2 strokeWidth={1.75} />
              </Button>
            </li>
          ))}
        </ul>
      )}
      {trim.cuts.length > 0 && (
        <ul className="insp-list">
          {trim.cuts.map(([a, b], idx) => (
            <li key={`${idx}-${a}-${b}`} className="flex items-center gap-1">
              <button
                type="button"
                className="insp-list-row flex-1"
                onClick={() => player.seekTo(a)}
              >
                <InspNum strong>Cut</InspNum>
                <span className="min-w-0 flex-1 truncate tnum">
                  {formatTimecode(a)} – {formatTimecode(b)}
                </span>
              </button>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Restore cut ${formatTimecode(a)} to ${formatTimecode(b)}`}
                onClick={() => edits.restoreCut(idx)}
              >
                <Trash2 strokeWidth={1.75} />
              </Button>
            </li>
          ))}
        </ul>
      )}
      <div className="insp-inout">
        <InOutCell
          label="In"
          ms={trim.start_ms}
          hint="Set in at playhead"
          shortcut="I"
          onClick={() => edits.setTrimPoint("in")}
        />
        <InOutCell
          label="Out"
          ms={trim.end_ms}
          hint="Set out at playhead"
          shortcut="O"
          onClick={() => edits.setTrimPoint("out")}
        />
      </div>
      <p className="insp-note">
        {summary ?? "Find long pauses in your voice and mark them for removal."}
      </p>
      <div className="flex gap-1.5">
        <DetectPausesButton tasks={tasks} hasCuts={trim.cuts.length > 0} />
        <Hint label="Reset trim and pauses">
          <Button
            variant="ghost"
            size="icon"
            aria-label="Reset trim and pauses"
            disabled={!isTrimDirty(trim, project.duration_ms)}
            onClick={() => edits.updateProject({ trim: resetTrim(trim, project.duration_ms) })}
          >
            <RotateCcw strokeWidth={1.75} />
          </Button>
        </Hint>
      </div>
    </InspectorGroup>
  );
}

function ChaptersGroup({ project, player }: InspectorContext) {
  const chapters = project.chapters ?? [];
  if (chapters.length === 0) return null;
  return (
    <InspectorGroup title="Chapters" aside={<InspNum>{chapters.length}</InspNum>}>
      <ul className="insp-list">
        {chapters.map((ch) => (
          <li key={ch.t_ms}>
            <button type="button" className="insp-list-row" onClick={() => player.seekTo(ch.t_ms)}>
              <InspNum>{rulerLabel(ch.t_ms)}</InspNum>
              <span className="min-w-0 flex-1 truncate">{ch.title}</span>
            </button>
          </li>
        ))}
      </ul>
    </InspectorGroup>
  );
}

function DisplaysGroup({ view, edits }: InspectorContext) {
  if (!view.multiMonitor) return null;
  const switches = view.monitorSwitches.length;
  return (
    <InspectorGroup
      title="Displays"
      aside={<InspNum>{`${switches} switch${switches === 1 ? "" : "es"}`}</InspNum>}
    >
      <ul className="insp-list">
        {view.monitorTracks.map((t) => (
          <li key={t.name} className="insp-list-row">
            <Monitor strokeWidth={1.75} className="insp-list-icon" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate">{t.name}</span>
            <InspNum>
              {t.width}×{t.height}
            </InspNum>
          </li>
        ))}
      </ul>
      <SliderField
        label="Switch transition"
        min={0}
        max={800}
        step={20}
        value={view.monitorTransitionMs}
        onChange={(v) => edits.updateProject({ monitor_transition_ms: v }, "monitor_transition_ms")}
        format={(v) => (v === 0 ? "Cut" : `${v} ms`)}
      />
    </InspectorGroup>
  );
}

export function CanvasTab(ctx: InspectorContext) {
  return (
    <>
      <ClipGroup {...ctx} />
      <HiddenRegionsGroup {...ctx} />
      <FormatGroup {...ctx} />
      <BackdropGroup {...ctx} />
      <FrameGroup {...ctx} />
      <StylePresetsGroup {...ctx} />
      <TrimGroup {...ctx} />
      <ChaptersGroup {...ctx} />
      <DisplaysGroup {...ctx} />
    </>
  );
}
