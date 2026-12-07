import { Clock, Frame, Stamp } from "lucide-react";
import { useState, useSyncExternalStore } from "react";
import {
  FRAME_CLOCK_KEY,
  isPreviewQuality,
  PREVIEW_QUALITY_KEY,
  type PreviewQuality,
} from "../../editor/video/previewSettings";
import { isBool, readJsonPref, readRawPref, writeJsonPref, writeRawPref } from "../../lib/prefs";
import {
  setWatermarkPreference,
  subscribeWatermarkPreference,
  watermarkPreference,
} from "../../lib/watermark";
import { type ChoiceOption, SegmentedControl, SwitchRow } from "../fields";
import { SettingsCard, SettingsPageHead, SettingsRow } from "./settingsTypes";

const SAFE_AREA_KEY = "reaper:stage:safe-area";

const QUALITY_OPTIONS: ChoiceOption<PreviewQuality>[] = [
  { value: "auto", label: "Auto" },
  { value: "half", label: "Half" },
  { value: "full", label: "Full" },
];

export function StudioSettingsPage() {
  const [quality, setQualityState] = useState<PreviewQuality>(() =>
    readRawPref(PREVIEW_QUALITY_KEY, isPreviewQuality, "auto"),
  );
  const [frameClock, setFrameClockState] = useState<boolean>(() =>
    readJsonPref(FRAME_CLOCK_KEY, isBool, false),
  );
  const [safeArea, setSafeAreaState] = useState<boolean>(() =>
    readJsonPref(SAFE_AREA_KEY, isBool, false),
  );
  const watermark = useSyncExternalStore(
    subscribeWatermarkPreference,
    watermarkPreference,
    watermarkPreference,
  );

  const setQuality = (next: PreviewQuality) => {
    setQualityState(next);
    writeRawPref(PREVIEW_QUALITY_KEY, next);
  };

  const setFrameClock = (next: boolean) => {
    setFrameClockState(next);
    writeJsonPref(FRAME_CLOCK_KEY, next);
  };

  const setSafeArea = (next: boolean) => {
    setSafeAreaState(next);
    writeJsonPref(SAFE_AREA_KEY, next);
  };

  return (
    <div className="settings-stack">
      <SettingsPageHead
        title="Studio & Export"
        accent="Craft"
        description="Stage playback fidelity, timeline overlays, and export signature defaults."
      />

      <SettingsCard title="Stage & Playback">
        <SettingsRow
          label="Preview resolution"
          hint="Auto uses the smooth proxy at screen sharpness; Half keeps low-power machines cool."
        >
          <SegmentedControl
            label="Preview resolution"
            value={quality}
            onChange={setQuality}
            options={QUALITY_OPTIONS}
          />
        </SettingsRow>
        <SwitchRow
          label="Frame-accurate timecode"
          hint="Show mm:ss:ff frame counters instead of tenths of a second in the transport."
          icon={<Clock className="size-3.5 text-ink-3" strokeWidth={1.75} />}
          checked={frameClock}
          onChange={setFrameClock}
        />
        <SwitchRow
          label="Social safe-area guides"
          hint="Overlay Reel, Shorts, and TikTok UI chrome margins on vertical projects by default."
          icon={<Frame className="size-3.5 text-ink-3" strokeWidth={1.75} />}
          checked={safeArea}
          onChange={setSafeArea}
        />
      </SettingsCard>

      <SettingsCard title="Export signature">
        <SwitchRow
          label="Include subtle Reaper watermark"
          hint="Adds a quiet corner signature to new exports unless overridden per project."
          icon={<Stamp className="size-3.5 text-ink-3" strokeWidth={1.75} />}
          checked={watermark}
          onChange={setWatermarkPreference}
        />
        <div className="settings-signature-preview" data-active={watermark ? "true" : "false"}>
          <span className="text-2xs text-ink-3">Signature preview</span>
          <span className="flex items-baseline gap-1.5 text-ink-2">
            <span className="text-xs">Made with</span>
            <span className="font-script settings-signature-mark">Reaper</span>
          </span>
        </div>
      </SettingsCard>
    </div>
  );
}
