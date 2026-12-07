import { ArrowLeft, Heart, Keyboard, SlidersHorizontal, Sparkles, Video } from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { SidebarTrigger } from "@/components/ui/sidebar";
import type { DashboardProps, Space } from "../dashboard/types";
import { AboutSettingsPage } from "./AboutSettingsPage";
import { CaptureSettingsPage } from "./CaptureSettingsPage";
import { GeneralSettingsPage } from "./GeneralSettingsPage";
import { ShortcutsSettingsPage } from "./ShortcutsSettingsPage";
import { StudioSettingsPage } from "./StudioSettingsPage";
import type { SettingsPage } from "./settingsTypes";

interface SettingsWorkspaceProps extends DashboardProps {
  space: Space;
  onSpaceChange: (space: Space) => void;
  onClose: () => void;
}

const NAV_ITEMS: { id: SettingsPage; label: string; Icon: typeof SlidersHorizontal }[] = [
  { id: "general", label: "General", Icon: SlidersHorizontal },
  { id: "capture", label: "Capture & Engine", Icon: Video },
  { id: "studio", label: "Studio & Export", Icon: Sparkles },
  { id: "shortcuts", label: "Shortcuts", Icon: Keyboard },
  { id: "about", label: "About & Support", Icon: Heart },
];

export function SettingsWorkspace(props: SettingsWorkspaceProps) {
  const [page, setPage] = useState<SettingsPage>("general");

  return (
    <div className="settings-shell">
      <header className="lib-header">
        <div className="lib-title">
          <SidebarTrigger aria-label="Toggle sidebar" />
          <Button variant="ghost" size="sm" onClick={props.onClose}>
            <ArrowLeft data-icon="inline-start" strokeWidth={1.75} />
            Library
          </Button>
          <h1 className="lib-title-text">Settings</h1>
          <span className="font-script settings-header-script">Reaper Studio</span>
        </div>
      </header>

      <div className="settings-layout">
        <nav className="settings-nav" aria-label="Settings sections">
          {NAV_ITEMS.map(({ id, label, Icon }) => {
            const active = page === id;
            return (
              <button
                key={id}
                type="button"
                className="settings-nav-item"
                data-active={active ? "true" : "false"}
                aria-current={active ? "page" : undefined}
                onClick={() => setPage(id)}
              >
                <Icon className="size-3.5 shrink-0" strokeWidth={1.75} />
                <span>{label}</span>
              </button>
            );
          })}
        </nav>

        <main className="settings-main scroll-y">
          <div className="settings-container">
            {page === "general" && (
              <GeneralSettingsPage
                {...props}
                space={props.space}
                onSpaceChange={props.onSpaceChange}
                onCloseSettings={props.onClose}
              />
            )}
            {page === "capture" && <CaptureSettingsPage {...props} />}
            {page === "studio" && <StudioSettingsPage />}
            {page === "shortcuts" && <ShortcutsSettingsPage />}
            {page === "about" && <AboutSettingsPage />}
          </div>
        </main>
      </div>
    </div>
  );
}
