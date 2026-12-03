import { SegmentedControl, SliderField } from "../../../components/fields";
import { cn } from "@/lib/utils";
import {
  type AudioLoudnessMetrics,
  type AudioMixConfig,
  DEFAULT_AUDIO_MIX,
} from "../../../lib/types";
import { InspectorGroup } from "./InspectorGroup";

export interface AudioMasteringPanelProps {
  mix: AudioMixConfig;
  loudness?: AudioLoudnessMetrics | null;
  rawBypass: boolean;
  onToggleRawBypass: (next: boolean) => void;
  onChangeMix: (patch: Partial<AudioMixConfig>) => void;
}

type MonitorMode = "raw" | "mastered";

const MONITOR_OPTIONS: { value: MonitorMode; label: string; hint: string }[] = [
  { value: "raw", label: "Raw", hint: "Hear the recording as captured" },
  { value: "mastered", label: "Mastered", hint: "Hear the cleaned, levelled mix" },
];

const PEAK_CEILING_DBTP = -1;
const ENVELOPE_W = 200;
const ENVELOPE_H = 36;
const ENVELOPE_HOLD = 0.22;
const ENVELOPE_LEAD = 0.08;

const signed = (v: number, digits: number) =>
  `${v < 0 ? "−" : v > 0 ? "+" : ""}${Math.abs(v).toFixed(digits)}`;
const formatDb = (v: number) => `${signed(v, 0)} dB`;
const formatMs = (v: number) => `${Math.round(v)} ms`;

function Meter({
  label,
  value,
  unit,
  warn,
}: {
  label: string;
  value: string;
  unit: string;
  warn?: boolean;
}) {
  return (
    <div className="flex flex-col gap-0.5 rounded-md bg-well px-2.5 py-1.5 inset-ring inset-ring-line">
      <dt className="text-2xs text-ink-3">{label}</dt>
      <dd className={cn("text-sm text-ink-1 mono", warn && "text-danger-ink")}>
        {value} <span className="text-2xs text-ink-3">{unit}</span>
      </dd>
    </div>
  );
}

function LoudnessReadout({
  loudness,
  targetLufs,
}: {
  loudness?: AudioLoudnessMetrics | null;
  targetLufs: number;
}) {
  if (!loudness) {
    return (
      <p className="insp-note">
        Masters to <span className="text-ink-1 mono">{signed(targetLufs, 0)} LUFS</span> with a{" "}
        <span className="text-ink-1 mono">{signed(PEAK_CEILING_DBTP, 0)} dBTP</span> ceiling.
      </p>
    );
  }
  return (
    <dl className="grid grid-cols-2 gap-1.5">
      <Meter label="Integrated" value={signed(loudness.integrated_lufs, 1)} unit="LUFS" />
      <Meter
        label="True peak"
        value={signed(loudness.true_peak_dbtp, 1)}
        unit="dBTP"
        warn={loudness.true_peak_dbtp > PEAK_CEILING_DBTP}
      />
    </dl>
  );
}

function envelopePath(depthDb: number, attackMs: number, releaseMs: number) {
  const total = attackMs + releaseMs;
  const span = 1 - ENVELOPE_HOLD - ENVELOPE_LEAD * 2;
  const x0 = ENVELOPE_LEAD * ENVELOPE_W;
  const x1 = x0 + (attackMs / total) * span * ENVELOPE_W;
  const x2 = x1 + ENVELOPE_HOLD * ENVELOPE_W;
  const x3 = x2 + (releaseMs / total) * span * ENVELOPE_W;
  const top = 3;
  const floor = top + (Math.abs(depthDb) / 18) * (ENVELOPE_H - top * 2);
  const ma = (x0 + x1) / 2;
  const mr = (x2 + x3) / 2;
  const pts = [
    `M0 ${top} L${x0} ${top}`,
    `C${ma} ${top} ${ma} ${floor} ${x1} ${floor}`,
    `L${x2} ${floor}`,
    `C${mr} ${floor} ${mr} ${top} ${x3} ${top}`,
    `L${ENVELOPE_W} ${top}`,
  ];
  const line = pts.join(" ").replaceAll(/\d+\.\d{2,}/g, (n) => Number(n).toFixed(1));
  return { line, area: `${line} L${ENVELOPE_W} ${ENVELOPE_H} L0 ${ENVELOPE_H} Z` };
}

function DuckEnvelope({
  depthDb,
  attackMs,
  releaseMs,
}: {
  depthDb: number;
  attackMs: number;
  releaseMs: number;
}) {
  const { line, area } = envelopePath(depthDb, attackMs, releaseMs);
  return (
    <svg
      viewBox={`0 0 ${ENVELOPE_W} ${ENVELOPE_H}`}
      preserveAspectRatio="none"
      className="h-9 w-full rounded-md bg-well text-primary-ink inset-ring inset-ring-line"
      aria-hidden="true"
    >
      <path d={area} fill="currentColor" fillOpacity={0.12} />
      <path
        d={line}
        fill="none"
        stroke="currentColor"
        strokeWidth={1.5}
        strokeLinejoin="round"
        vectorEffect="non-scaling-stroke"
      />
    </svg>
  );
}

function DuckingControls({
  mix,
  onChangeMix,
}: Pick<AudioMasteringPanelProps, "mix" | "onChangeMix">) {
  const depth = mix.duck_depth_db ?? DEFAULT_AUDIO_MIX.duck_depth_db ?? -10;
  const attack = mix.duck_attack_ms ?? DEFAULT_AUDIO_MIX.duck_attack_ms ?? 45;
  const release = mix.duck_release_ms ?? DEFAULT_AUDIO_MIX.duck_release_ms ?? 380;
  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-baseline justify-between gap-2">
        <span className="sfield-label">Ducking</span>
        <span className="text-2xs text-ink-3">Dips the bed while you talk</span>
      </div>
      <DuckEnvelope depthDb={depth} attackMs={attack} releaseMs={release} />
      <SliderField
        label="Depth"
        min={-18}
        max={-4}
        step={1}
        value={depth}
        onChange={(v) => onChangeMix({ duck_depth_db: v })}
        format={formatDb}
      />
      <SliderField
        label="Attack"
        min={20}
        max={120}
        step={5}
        value={attack}
        onChange={(v) => onChangeMix({ duck_attack_ms: v })}
        format={formatMs}
      />
      <SliderField
        label="Release"
        min={150}
        max={800}
        step={10}
        value={release}
        onChange={(v) => onChangeMix({ duck_release_ms: v })}
        format={formatMs}
      />
    </div>
  );
}

export function AudioMasteringPanel({
  mix,
  loudness,
  rawBypass,
  onToggleRawBypass,
  onChangeMix,
}: AudioMasteringPanelProps) {
  const ducking = mix.auto_duck_system !== false || mix.auto_duck_music;
  return (
    <InspectorGroup
      title="Mastering"
      aside={
        <SegmentedControl<MonitorMode>
          label="Monitor"
          size="xs"
          value={rawBypass ? "raw" : "mastered"}
          onChange={(mode) => onToggleRawBypass(mode === "raw")}
          options={MONITOR_OPTIONS}
        />
      }
    >
      <LoudnessReadout loudness={loudness} targetLufs={mix.target_lufs} />
      {ducking && <DuckingControls mix={mix} onChangeMix={onChangeMix} />}
    </InspectorGroup>
  );
}
