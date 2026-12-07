import type { ReactNode } from "react";

export type SettingsPage = "general" | "capture" | "studio" | "shortcuts" | "about";

export const REAPER_REPO_URL = "https://github.com/KitsuneKode/reaper-dev";
export const KUWAI_REPO_URL = "https://github.com/KitsuneKode/kuwai";
export const COFFEE_URL = "https://buymeacoffee.com/kitsunekode";

export function SettingsPageHead({
  title,
  accent,
  description,
}: {
  title: string;
  accent?: string;
  description: string;
}) {
  return (
    <div className="settings-page-head">
      <h2 className="settings-page-title">
        <span>{title}</span>
        {accent && <span className="font-script settings-page-accent">{accent}</span>}
      </h2>
      <p className="settings-page-desc">{description}</p>
    </div>
  );
}

export function SettingsCard({
  title,
  aside,
  children,
}: {
  title: string;
  aside?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="settings-card" aria-label={title}>
      <div className="settings-card-head">
        <h3>{title}</h3>
        {aside}
      </div>
      <div className="settings-card-body">{children}</div>
    </section>
  );
}

export function SettingsRow({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <div className="settings-row">
      <div className="settings-row-copy">
        <span className="settings-row-label">{label}</span>
        {hint && <span className="settings-row-hint">{hint}</span>}
      </div>
      <div className="settings-row-control">{children}</div>
    </div>
  );
}
