import { memo } from "react";

export type SafeAreaPlatform = "off" | "reels" | "tiktok" | "shorts";

export interface SafeAreaOverlayProps {
  platform: SafeAreaPlatform;
}

interface SafeAreaLayout {
  badge: string;
  topPct: number;
  bottomPct: number;
  rightPct: number;
  railTopPct: number;
  leftPct: number;
}

const PLATFORM_LAYOUTS: Record<Exclude<SafeAreaPlatform, "off">, SafeAreaLayout> = {
  reels: {
    badge: "Reels safe zone",
    topPct: 12,
    bottomPct: 24,
    rightPct: 16,
    railTopPct: 46,
    leftPct: 4,
  },
  tiktok: {
    badge: "TikTok safe zone",
    topPct: 12,
    bottomPct: 26,
    rightPct: 17,
    railTopPct: 42,
    leftPct: 4,
  },
  shorts: {
    badge: "Shorts safe zone",
    topPct: 11,
    bottomPct: 22,
    rightPct: 16,
    railTopPct: 44,
    leftPct: 4,
  },
};

export const SafeAreaOverlay = memo(function SafeAreaOverlay({ platform }: SafeAreaOverlayProps) {
  if (platform === "off") return null;
  const spec = PLATFORM_LAYOUTS[platform];

  return (
    <div
      className="pointer-events-none absolute inset-0 z-10 overflow-hidden select-none"
      aria-hidden="true"
    >
      <div
        className="absolute inset-x-0 top-0 border-b border-dashed border-annot-spot-line bg-scrim/55"
        style={{ height: `${spec.topPct}%` }}
      />
      <div
        className="absolute right-0 flex items-center justify-center border-y border-l border-dashed border-annot-spot-line bg-scrim/55"
        style={{
          top: `${spec.railTopPct}%`,
          bottom: `${spec.bottomPct}%`,
          width: `${spec.rightPct}%`,
        }}
      >
        <span className="text-2xs font-medium text-pill-ink-2">UI</span>
      </div>
      <div
        className="absolute inset-x-0 bottom-0 flex items-center justify-center border-t border-dashed border-annot-spot-line bg-scrim/60"
        style={{ height: `${spec.bottomPct}%` }}
      >
        <span className="text-2xs font-medium text-pill-ink-2">Caption & audio bar</span>
      </div>
      <div
        className="absolute rounded-sm border border-dashed border-primary-line/70"
        style={{
          top: `${spec.topPct}%`,
          bottom: `${spec.bottomPct}%`,
          left: `${spec.leftPct}%`,
          right: `${spec.rightPct}%`,
        }}
      />
      <span className="absolute top-2.5 left-2.5 inline-flex items-center rounded-full border border-osd-line bg-osd-bg px-2 py-0.5 text-2xs font-medium text-pill-ink-1 backdrop-blur-md">
        {spec.badge}
      </span>
    </div>
  );
});
