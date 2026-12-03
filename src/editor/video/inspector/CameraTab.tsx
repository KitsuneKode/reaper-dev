import { Plus, Trash2 } from "lucide-react";
import { RulerCropper } from "../../../components/RulerCropper";
import { cn } from "@/lib/utils";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { SegmentedControl, SliderField, SwitchRow } from "../../../components/fields";
import { formatTimecode } from "../../../lib/spring";
import type { WebcamKeyframe, WebcamLayoutMode, WebcamShape } from "../../../lib/types";
import { type InspectorContext, InspectorGroup, InspNum } from "./InspectorGroup";

const SHAPES: { value: WebcamShape; label: string }[] = [
  { value: "circle", label: "Circle" },
  { value: "squircle", label: "Squircle" },
  { value: "rounded", label: "Rounded" },
];

const PLACEMENTS: { id: string; label: string; x: number; y: number }[] = [
  { id: "tl", label: "Top left", x: 0.14, y: 0.18 },
  { id: "tr", label: "Top right", x: 0.86, y: 0.18 },
  { id: "ml", label: "Mid left", x: 0.14, y: 0.5 },
  { id: "mr", label: "Mid right", x: 0.86, y: 0.5 },
  { id: "bl", label: "Bottom left", x: 0.14, y: 0.82 },
  { id: "br", label: "Bottom right", x: 0.86, y: 0.82 },
];

function BubbleGroup({ view, edits }: InspectorContext) {
  const { webcam } = view;
  const off = !webcam.enabled;
  return (
    <InspectorGroup
      title="Bubble"
      aside={<InspNum>{off ? "Off" : `${Math.round(webcam.size * 100)}%`}</InspNum>}
    >
      <SwitchRow
        label="Show camera"
        checked={webcam.enabled}
        onChange={(v) => edits.updateWebcam({ enabled: v })}
      />
      <div className={cn("ve-stack", off && "is-off")} aria-disabled={off} inert={off}>
        <SegmentedControl<WebcamShape>
          label="Shape"
          full
          size="sm"
          value={webcam.shape}
          onChange={(v) => edits.updateWebcam({ shape: v })}
          options={SHAPES}
        />
        <div className="space-y-1.5">
          <div className="flex items-center justify-between text-xs text-muted-foreground">
            <span>Placement</span>
            <span className="tnum">
              {Math.round(webcam.x * 100)}%, {Math.round(webcam.y * 100)}%
            </span>
          </div>
          <div className="grid grid-cols-2 gap-1">
            {PLACEMENTS.map((p) => {
              const active = Math.abs(webcam.x - p.x) < 0.06 && Math.abs(webcam.y - p.y) < 0.08;
              return (
                <Button
                  key={p.id}
                  variant={active ? "default" : "secondary"}
                  size="sm"
                  disabled={off}
                  onClick={() => edits.updateWebcam({ x: p.x, y: p.y })}
                >
                  {p.label}
                </Button>
              );
            })}
          </div>
          <p className="insp-note">Drag bubble on preview to move, or drag its corner to resize.</p>
        </div>
        <SliderField
          label="Size"
          min={0.1}
          max={0.6}
          step={0.01}
          value={webcam.size}
          disabled={off}
          onChange={(v) => edits.updateWebcam({ size: v })}
          format={(v) => `${Math.round(v * 100)}%`}
        />
        <SwitchRow
          label="Shrink while zoomed"
          checked={webcam.auto_shrink_on_zoom}
          onChange={(v) => edits.updateWebcam({ auto_shrink_on_zoom: v })}
          disabled={off}
        />
        <SliderField
          label="Edge blur"
          min={0}
          max={1}
          step={0.02}
          value={webcam.bg_blur ?? 0}
          disabled={off}
          onChange={(v) => edits.updateWebcam({ bg_blur: v })}
          format={(v) => `${Math.round(v * 100)}%`}
        />
      </div>
    </InspectorGroup>
  );
}

function LayoutKeyframesGroup({ project, view, edits, player }: InspectorContext) {
  const { webcam } = view;
  const off = !webcam.enabled;
  const keyframes = webcam.keyframes ?? [];
  const addKeyframe = (mode: WebcamLayoutMode) => {
    const start = Math.max(project.trim.start_ms, Math.round(player.playheadRef.current));
    const end = Math.min(project.trim.end_ms, start + 2500);
    if (end <= start + 200) return;
    const next: WebcamKeyframe = { id: `wc-${Date.now()}`, start_ms: start, end_ms: end, mode };
    edits.updateWebcam({
      keyframes: [...keyframes, next].toSorted((a, b) => a.start_ms - b.start_ms),
    });
  };
  const removeKeyframe = (id: string) => {
    edits.updateWebcam({ keyframes: keyframes.filter((k) => k.id !== id) });
  };
  return (
    <InspectorGroup
      title="Layout keyframes"
      disabled={off}
      aside={keyframes.length > 0 ? <InspNum>{keyframes.length}</InspNum> : undefined}
    >
      <div className="flex gap-1.5">
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          disabled={off}
          onClick={() => addKeyframe("fullscreen")}
        >
          <Plus data-icon="inline-start" strokeWidth={2} />
          Full
        </Button>
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          disabled={off}
          onClick={() => addKeyframe("split")}
        >
          <Plus data-icon="inline-start" strokeWidth={2} />
          Split
        </Button>
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          disabled={off}
          onClick={() => addKeyframe("hidden")}
        >
          <Plus data-icon="inline-start" strokeWidth={2} />
          Hide
        </Button>
      </div>
      {keyframes.length > 0 ? (
        <ul className="insp-list">
          {keyframes.map((kf) => (
            <li key={kf.id} className="flex items-center gap-1">
              <button
                type="button"
                className="insp-list-row flex-1"
                disabled={off}
                onClick={() => player.seekTo(kf.start_ms)}
              >
                <span className="capitalize">{kf.mode}</span>
                <InspNum>
                  {formatTimecode(kf.start_ms)} – {formatTimecode(kf.end_ms)}
                </InspNum>
              </button>
              <Button
                variant="ghost"
                size="icon-sm"
                disabled={off}
                aria-label={`Remove ${kf.mode} keyframe`}
                onClick={() => removeKeyframe(kf.id)}
              >
                <Trash2 strokeWidth={1.75} />
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="insp-note">
          Morph camera into full-screen intro, split view, or hidden spans.
        </p>
      )}
    </InspectorGroup>
  );
}

function FramingGroup({ view, edits }: InspectorContext) {
  const { webcam } = view;
  const off = !webcam.enabled;
  return (
    <InspectorGroup title="Framing" disabled={off}>
      <RulerCropper
        label="Framing"
        shape={webcam.shape}
        disabled={off}
        value={{ zoom: webcam.crop_zoom ?? 1, x: webcam.crop_x ?? 0, y: webcam.crop_y ?? 0 }}
        onChange={(c) => edits.updateWebcam({ crop_zoom: c.zoom, crop_x: c.x, crop_y: c.y })}
      />
      <SwitchRow
        label="Mirror"
        checked={webcam.mirror}
        onChange={(v) => edits.updateWebcam({ mirror: v })}
        disabled={off}
      />
      <SwitchRow
        label="Outline"
        checked={webcam.border}
        onChange={(v) => edits.updateWebcam({ border: v })}
        disabled={off}
      />
    </InspectorGroup>
  );
}

function DeviceGroup({ view, camera }: InspectorContext) {
  const off = !view.webcam.enabled;
  return (
    <InspectorGroup
      title="Device"
      disabled={off}
      aside={camera.active ? <Badge>Live</Badge> : undefined}
    >
      <label className="sr-only" htmlFor="cam-source">
        Camera source
      </label>
      <select
        id="cam-source"
        className="select w-full"
        disabled={off}
        value={camera.deviceId}
        onChange={(e) => camera.selectDevice(e.target.value)}
      >
        <option value="">Default camera</option>
        {camera.devices.map((c, i) => (
          <option key={c.deviceId || `cam-${c.label || "default"}-${c.groupId}`} value={c.deviceId}>
            {c.label || `Camera ${i + 1}`}
          </option>
        ))}
      </select>
      <Button variant="secondary" className="w-full" disabled={off} onClick={camera.toggle}>
        {camera.active ? "Disconnect" : "Connect live camera"}
      </Button>
      <p className="insp-note">
        iPhone: <code className="mono ink-2">reaper iphone-cam --url …</code>
        {camera.inventory?.has_usbmuxd ? " (USB ready)" : ""}
      </p>
    </InspectorGroup>
  );
}

export function CameraTab(ctx: InspectorContext) {
  return (
    <>
      <BubbleGroup {...ctx} />
      <LayoutKeyframesGroup {...ctx} />
      <FramingGroup {...ctx} />
      <DeviceGroup {...ctx} />
    </>
  );
}
