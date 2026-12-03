import { Image, Monitor, Plus, RotateCcw, Sparkles, Trash2, Wand2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { SegmentedControl, SliderField, SwitchRow } from "../../../components/fields";
import { Hint } from "../../../components/hint";
import { fileName } from "../../../lib/files";
import { BACKDROP_PRESETS, backdropCss, backdropOf } from "../../../lib/presets";
import { formatDuration, formatTimecode, outputDurationMs } from "../../../lib/spring";
import type { SpeedRamp } from "../../../lib/types";
import {
  BYTES_PER_MB,
  estimateShareBytes,
  FRAME_ASPECTS,
  FRAME_FITS,
  SOCIAL_PRESETS,
  type SocialPresetId,
  SPEEDS,
} from "../constants";
import { resetTrim } from "../projectEdits";
import { isTrimDirty, rulerLabel, silenceSummary } from "../timeline";
import { useEffect, useState } from "react";
import { deleteStudioPreset, listStudioPresets, saveStudioPreset } from "../../../lib/bridge";
import type { StudioPreset } from "../../../lib/types";
import type { SafeAreaPlatform } from "../SafeAreaOverlay";
import { type InspectorContext, InspectorGroup, InspNum } from "./InspectorGroup";

function ClipGroup({ project, frames }: InspectorContext) {
  const clipName = project.demo_mode ? "Sample take" : fileName(project.video_path) || "Recording";
  const thumb = frames[Math.floor(frames.length / 3)] ?? frames[0];
  return (
    <InspectorGroup
      title="Clip"
      aside={<InspNum>{formatDuration(outputDurationMs(project.trim))} out</InspNum>}
    >
      <div className="insp-clip">
        <span className="insp-clip-thumb">
          {thumb && <img src={thumb} alt="" draggable={false} />}
        </span>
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
          onChange={(v) => edits.updateProject({ backdrop: { ...backdrop, image_blur: v } })}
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
      {project.frame.aspect !== "auto" && (
        <SegmentedControl
          label="Framing"
          full
          size="sm"
          value={project.frame.fit ?? "fit"}
          onChange={(fit) => edits.updateFrame({ fit })}
          options={FRAME_FITS}
        />
      )}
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

function SocialGroup({ project, social, onSocialPreset }: InspectorContext) {
  const out = outputDurationMs(project.trim);
  return (
    <InspectorGroup title="Share to" aside={social ? <InspNum>{social.label}</InspNum> : undefined}>
      <SegmentedControl<SocialPresetId>
        label="Social preset"
        variant="pill"
        size="xs"
        value={social?.id ?? null}
        onChange={(id) => {
          const next = SOCIAL_PRESETS.find((s) => s.id === id);
          if (next) onSocialPreset(next);
        }}
        options={SOCIAL_PRESETS.map((s) => ({ value: s.id, label: s.label, hint: s.hint }))}
      />
      {social?.maxBytes ? (
        <p className="insp-note tnum">
          {socialFitNote(out, social.maxBytes, social.maxHeight, social.fps ?? project.fps)}
        </p>
      ) : (
        <p className="insp-note">Sets the canvas and the export size in one click.</p>
      )}
    </InspectorGroup>
  );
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
      disabled={tasks.analyzing}
      onClick={() => void tasks.detectSilences()}
    >
      {tasks.analyzing ? (
        <Spinner data-icon="inline-start" />
      ) : (
        <Wand2 data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />
      )}
      {tasks.analyzing ? "Listening…" : hasCuts ? "Detect again" : "Detect pauses"}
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
  const addRamp = (speed: number) => {
    const start = Math.max(trim.start_ms, Math.round(player.playheadRef.current));
    const end = Math.min(trim.end_ms, start + 3000);
    if (end <= start + 250) return;
    const next: SpeedRamp = { id: `ramp-${Date.now()}`, start_ms: start, end_ms: end, speed };
    edits.updateProject({
      trim: {
        ...trim,
        speed_ramps: [...ramps, next].toSorted((a, b) => a.start_ms - b.start_ms),
      },
    });
  };
  const removeRamp = (id: string) => {
    edits.updateProject({
      trim: { ...trim, speed_ramps: ramps.filter((r) => r.id !== id) },
    });
  };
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
          <Plus data-icon="inline-start" strokeWidth={2} />
          2× span
        </Button>
        <Button variant="secondary" size="sm" className="flex-1" onClick={() => addRamp(4)}>
          <Plus data-icon="inline-start" strokeWidth={2} />
          4× span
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
        onChange={(v) => edits.updateProject({ monitor_transition_ms: v })}
        format={(v) => (v === 0 ? "Cut" : `${v} ms`)}
      />
    </InspectorGroup>
  );
}

const SAFE_AREA_OPTIONS: { value: SafeAreaPlatform; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "reels", label: "Reels" },
  { value: "tiktok", label: "TikTok" },
  { value: "shorts", label: "Shorts" },
];

function SafeAreaGroup({ safeArea, onChangeSafeArea }: InspectorContext) {
  return (
    <InspectorGroup
      title="Safe zone guides"
      aside={<InspNum>{safeArea === "off" ? "Off" : safeArea}</InspNum>}
    >
      <SegmentedControl<SafeAreaPlatform>
        label="Platform safe area overlay"
        full
        size="sm"
        value={safeArea}
        onChange={onChangeSafeArea}
        options={SAFE_AREA_OPTIONS}
      />
    </InspectorGroup>
  );
}

function StylePresetsGroup({ project, edits }: InspectorContext) {
  const [presets, setPresets] = useState<StudioPreset[]>([]);
  const [draftName, setDraftName] = useState("");
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let active = true;
    void listStudioPresets().then((list) => {
      if (active) setPresets(list);
    });
    return () => {
      active = false;
    };
  }, []);

  const handleSave = async () => {
    const name = draftName.trim() || `Style ${presets.length + 1}`;
    setSaving(true);
    try {
      const saved = await saveStudioPreset({
        id: "",
        name,
        backdrop: project.backdrop,
        frame: project.frame,
        smooth_cursor: project.smooth_cursor,
        click_ripples: project.click_ripples,
        show_keystrokes: project.show_keystrokes,
        cursor_scale: project.cursor_scale,
        cursor_style: project.cursor_style,
        caption_style: project.caption_style,
        webcam: project.webcam,
        audio_mix: project.audio_mix,
      });
      setPresets((cur) => [...cur.filter((p) => p.id !== saved.id), saved]);
      setDraftName("");
    } finally {
      setSaving(false);
    }
  };

  const applyPreset = (preset: StudioPreset) => {
    edits.updateProject({
      backdrop: preset.backdrop,
      frame: preset.frame,
      smooth_cursor: preset.smooth_cursor,
      click_ripples: preset.click_ripples,
      show_keystrokes: preset.show_keystrokes,
      cursor_scale: preset.cursor_scale,
      cursor_style: preset.cursor_style,
      caption_style: preset.caption_style,
      webcam: preset.webcam,
      audio_mix: preset.audio_mix,
    });
  };

  const removePreset = async (id: string) => {
    await deleteStudioPreset(id);
    setPresets((cur) => cur.filter((p) => p.id !== id));
  };

  return (
    <InspectorGroup title="Style presets" aside={<InspNum>{presets.length}</InspNum>}>
      <div className="flex gap-1.5">
        <input
          value={draftName}
          onChange={(e) => setDraftName(e.target.value)}
          placeholder="Preset name…"
          aria-label="Style preset name"
          className="h-7 min-w-0 flex-1 rounded-md border border-border bg-background px-2 text-xs text-foreground"
        />
        <Button variant="secondary" size="sm" disabled={saving} onClick={() => void handleSave()}>
          <Plus data-icon="inline-start" strokeWidth={2} />
          Save
        </Button>
      </div>
      {presets.length > 0 && (
        <ul className="insp-list">
          {presets.map((p) => (
            <li key={p.id} className="flex items-center gap-1">
              <button type="button" className="insp-list-row flex-1" onClick={() => applyPreset(p)}>
                <span className="min-w-0 flex-1 truncate">{p.name}</span>
                <InspNum>{p.frame.aspect}</InspNum>
              </button>
              <Button
                variant="ghost"
                size="icon-xs"
                aria-label={`Delete preset ${p.name}`}
                onClick={() => void removePreset(p.id)}
              >
                <X className="size-3" strokeWidth={2} />
              </Button>
            </li>
          ))}
        </ul>
      )}
    </InspectorGroup>
  );
}

export function CanvasTab(ctx: InspectorContext) {
  return (
    <>
      <ClipGroup {...ctx} />
      <SocialGroup {...ctx} />
      <SafeAreaGroup {...ctx} />
      <StylePresetsGroup {...ctx} />
      <BackdropGroup {...ctx} />
      <FrameGroup {...ctx} />
      <TrimGroup {...ctx} />
      <ChaptersGroup {...ctx} />
      <DisplaysGroup {...ctx} />
    </>
  );
}
