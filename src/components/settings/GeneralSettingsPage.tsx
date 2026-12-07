import { Film, Image, Moon, Sun, SunMoon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { folderRevealTarget } from "../../lib/files";
import type { ThemePref } from "../../lib/types";
import { FolderHint } from "../dashboard/LibraryParts";
import type { DashboardProps, Space } from "../dashboard/types";
import { type ChoiceOption, SegmentedControl } from "../fields";
import { SettingsCard, SettingsPageHead, SettingsRow } from "./settingsTypes";

const THEME_OPTIONS: ChoiceOption<ThemePref>[] = [
  {
    value: "auto",
    label: (
      <>
        <SunMoon strokeWidth={1.75} />
        Auto
      </>
    ),
  },
  {
    value: "dark",
    label: (
      <>
        <Moon strokeWidth={1.75} />
        Dark
      </>
    ),
  },
  {
    value: "light",
    label: (
      <>
        <Sun strokeWidth={1.75} />
        Light
      </>
    ),
  },
];

const SPACE_OPTIONS: ChoiceOption<Space>[] = [
  {
    value: "video",
    label: (
      <>
        <Film strokeWidth={1.75} />
        Recordings
      </>
    ),
  },
  {
    value: "screenshot",
    label: (
      <>
        <Image strokeWidth={1.75} />
        Screenshots
      </>
    ),
  },
];

const FOLDER_ROWS: [Space, string, string][] = [
  ["video", "Recording exports", "Rendered MP4, WebM, and GIF exports"],
  ["screenshot", "Screenshots", "Captured and annotated PNG stills"],
];

interface GeneralSettingsPageProps extends DashboardProps {
  space: Space;
  onSpaceChange: (space: Space) => void;
  onCloseSettings: () => void;
}

export function GeneralSettingsPage(props: GeneralSettingsPageProps) {
  const {
    themePref,
    onThemePrefChange,
    space,
    onSpaceChange,
    capabilities,
    projects,
    lastExportPath,
    onToast,
    onOpenSampleVideo,
    onOpenSampleScreenshot,
    onCloseSettings,
  } = props;

  const openSample = (fn: () => void) => () => {
    onCloseSettings();
    fn();
  };

  return (
    <div className="settings-stack">
      <SettingsPageHead
        title="General"
        accent="Appearance"
        description="Theme, default library space, output folders, and sandboxed sample projects."
      />

      <SettingsCard title="Appearance">
        <SettingsRow label="Theme" hint="Follow your desktop appearance or lock dark or light.">
          <SegmentedControl
            label="Theme"
            value={themePref}
            onChange={onThemePrefChange}
            options={THEME_OPTIONS}
          />
        </SettingsRow>
        <SettingsRow
          label="Starting library"
          hint="Which space opens first when you launch Reaper."
        >
          <SegmentedControl
            label="Starting library"
            value={space}
            onChange={onSpaceChange}
            options={SPACE_OPTIONS}
          />
        </SettingsRow>
      </SettingsCard>

      <SettingsCard title="Folders">
        {FOLDER_ROWS.map(([kind, label, hint]) => (
          <SettingsRow key={kind} label={label} hint={hint}>
            <FolderHint
              space={kind}
              className="row-value"
              target={
                capabilities.bridge_connected
                  ? folderRevealTarget(kind, projects, lastExportPath)
                  : null
              }
              onToast={onToast}
            />
          </SettingsRow>
        ))}
      </SettingsCard>

      <SettingsCard title="Sandbox">
        <SettingsRow
          label="Try the editors"
          hint="Open a built-in recording or screenshot without touching your library."
        >
          <span className="flex gap-1.5">
            <Button variant="secondary" size="sm" onClick={openSample(onOpenSampleVideo)}>
              Recording
            </Button>
            <Button variant="secondary" size="sm" onClick={openSample(onOpenSampleScreenshot)}>
              Screenshot
            </Button>
          </span>
        </SettingsRow>
      </SettingsCard>
    </div>
  );
}
