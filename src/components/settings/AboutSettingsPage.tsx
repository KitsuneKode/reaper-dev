import { ArrowUpRight, Coffee, Sparkles, Star } from "lucide-react";
import { Button } from "@/components/ui/button";
import { BrandMark } from "../Brand";
import {
  COFFEE_URL,
  KUWAI_REPO_URL,
  REAPER_REPO_URL,
  SettingsCard,
  SettingsPageHead,
} from "./settingsTypes";

export function AboutSettingsPage() {
  return (
    <div className="settings-stack">
      <SettingsPageHead
        title="About & Support"
        accent="Independent"
        description="Local-first screen recording, screenshot annotation, and AI-assisted editing for Linux."
      />

      <div className="settings-about-hero">
        <div className="flex items-center gap-3.5">
          <BrandMark size={36} />
          <div className="flex min-w-0 flex-col">
            <span className="flex items-baseline gap-2">
              <span className="text-lg font-semibold tracking-tight text-ink-1">Reaper</span>
              <span className="font-script settings-about-script">Studio</span>
            </span>
            <span className="mono tnum text-xs text-ink-3">Version {__APP_VERSION__}</span>
          </div>
        </div>
        <p className="text-xs leading-relaxed text-ink-2">
          Built for fast, local, privacy-first captures on Wayland and Hyprland. No cloud uploads,
          no accounts, and hardware-accelerated encoding straight from your own machine.
        </p>
      </div>

      <SettingsCard title="Support independent open source">
        <div className="settings-support-grid">
          <div className="settings-support-card">
            <div className="flex flex-col gap-1">
              <span className="text-sm font-medium text-ink-1">Star on GitHub</span>
              <span className="text-xs text-ink-3">
                Helps other Linux creators discover Reaper and keeps development visible.
              </span>
            </div>
            <Button
              variant="secondary"
              size="sm"
              nativeButton={false}
              render={
                <a href={REAPER_REPO_URL} target="_blank" rel="noopener noreferrer">
                  <Star data-icon="inline-start" strokeWidth={1.75} />
                  Star Reaper
                  <ArrowUpRight data-icon="inline-end" strokeWidth={1.75} />
                </a>
              }
            />
          </div>

          <div className="settings-support-card">
            <div className="flex flex-col gap-1">
              <span className="text-sm font-medium text-ink-1">Buy a coffee</span>
              <span className="text-xs text-ink-3">
                Optional tip to help fund late-night GPU, audio, and Wayland engineering.
              </span>
            </div>
            <Button
              variant="outline"
              size="sm"
              nativeButton={false}
              render={
                <a href={COFFEE_URL} target="_blank" rel="noopener noreferrer">
                  <Coffee data-icon="inline-start" strokeWidth={1.75} />
                  Buy a coffee
                  <ArrowUpRight data-icon="inline-end" strokeWidth={1.75} />
                </a>
              }
            />
          </div>
        </div>
      </SettingsCard>

      <SettingsCard title="Companion desktop">
        <div className="row">
          <span className="flex items-center gap-2 text-ink-2">
            <Sparkles className="size-3.5 text-ink-3" strokeWidth={1.75} />
            <span>kuwai — calm Hyprland desktop with built-in Reaper capture</span>
          </span>
          <Button
            variant="ghost"
            size="sm"
            nativeButton={false}
            render={
              <a href={KUWAI_REPO_URL} target="_blank" rel="noopener noreferrer">
                Explore kuwai
                <ArrowUpRight data-icon="inline-end" strokeWidth={1.75} />
              </a>
            }
          />
        </div>
      </SettingsCard>
    </div>
  );
}
