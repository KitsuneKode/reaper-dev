import { AppWindow, Camera, Crop, Mic, Monitor, RefreshCw, Sparkles } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { CaptureSource } from "../../lib/types";
import { capabilityRows, engineSummary } from "../dashboard/model";
import type { DashboardProps } from "../dashboard/types";
import { type ChoiceOption, SegmentedControl, SwitchRow } from "../fields";
import { SettingsCard, SettingsPageHead, SettingsRow } from "./settingsTypes";

const SOURCE_OPTIONS: ChoiceOption<CaptureSource>[] = [
  {
    value: "screen",
    label: (
      <>
        <Monitor strokeWidth={1.75} />
        Screen
      </>
    ),
  },
  {
    value: "region",
    label: (
      <>
        <Crop strokeWidth={1.75} />
        Region
      </>
    ),
  },
  {
    value: "window",
    label: (
      <>
        <AppWindow strokeWidth={1.75} />
        Window
      </>
    ),
  },
];

export function CaptureSettingsPage(props: DashboardProps) {
  const {
    source,
    onSourceChange,
    micEnabled,
    onToggleMic,
    webcamEnabled,
    onToggleWebcam,
    autoZoom,
    onToggleAutoZoom,
    capabilities,
    checkingEngine,
    onRetryEngine,
  } = props;

  return (
    <div className="settings-stack">
      <SettingsPageHead
        title="Capture & Engine"
        accent="Hardware"
        description="Default recording inputs, click-driven auto-zoom, and local capture engine diagnostics."
      />

      <SettingsCard title="Recording defaults">
        <SettingsRow
          label="Capture source"
          hint="What quick record captures when you press Record."
        >
          <SegmentedControl
            label="Capture source"
            value={source}
            onChange={onSourceChange}
            options={SOURCE_OPTIONS}
          />
        </SettingsRow>
        <SwitchRow
          label="Microphone"
          hint="Record your voice on a separate track for mastering and voice cleanup."
          icon={<Mic className="size-3.5 text-ink-3" strokeWidth={1.75} />}
          checked={micEnabled}
          onChange={onToggleMic}
        />
        <SwitchRow
          label="Webcam overlay"
          hint="Capture a picture-in-picture camera stream alongside the screen."
          icon={<Camera className="size-3.5 text-ink-3" strokeWidth={1.75} />}
          checked={webcamEnabled}
          onChange={onToggleWebcam}
        />
        <SwitchRow
          label="Auto-zoom on clicks"
          hint="Place smooth zoom keyframes around pointer clicks automatically."
          icon={<Sparkles className="size-3.5 text-ink-3" strokeWidth={1.75} />}
          checked={autoZoom}
          onChange={onToggleAutoZoom}
        />
      </SettingsCard>

      <SettingsCard
        title="Local engine"
        aside={
          <span className="flex items-center gap-2">
            <span className="row-value">{engineSummary(capabilities)}</span>
            <Button variant="secondary" size="xs" disabled={checkingEngine} onClick={onRetryEngine}>
              <RefreshCw data-icon="inline-start" strokeWidth={1.75} />
              {checkingEngine ? "Checking…" : "Check again"}
            </Button>
          </span>
        }
      >
        {capabilities.bridge_connected ? (
          capabilityRows(capabilities).map(([label, ok]) => (
            <div key={label} className="row">
              <span>{label}</span>
              <span className="row-value" data-ok={ok ? "true" : "false"}>
                {ok ? "Available" : "Missing"}
              </span>
            </div>
          ))
        ) : (
          <p className="sheet-note">
            Engine offline. Recording and export need the local Reaper bridge; sample editors still
            open without it.
          </p>
        )}
      </SettingsCard>
    </div>
  );
}
