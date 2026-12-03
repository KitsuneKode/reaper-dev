import type { CSSProperties } from "react";
import { formatPrepPhase } from "../hooks/useMediaPrep";
import type { MediaPrepProgress } from "../lib/bridge";
import { BAYER_MASK_STEPS, bayerStepForPercent, DITHER_STEPS } from "../lib/dither";

interface DitherPrepOverlayProps {
  progress: MediaPrepProgress;
  variant: "card" | "stage";
}

export function DitherPrepOverlay({ progress, variant }: DitherPrepOverlayProps) {
  const pct = Math.max(0, Math.min(100, Math.round(progress.overall_pct)));
  const step = Math.min(DITHER_STEPS - 2, bayerStepForPercent(pct));
  const maskUrl = BAYER_MASK_STEPS[step]!;
  const label = formatPrepPhase(progress.phase);
  const veilStyle: CSSProperties = {
    maskImage: maskUrl,
    WebkitMaskImage: maskUrl,
    maskRepeat: "repeat",
    WebkitMaskRepeat: "repeat",
    maskSize: variant === "card" ? "16px 16px" : "24px 24px",
    WebkitMaskSize: variant === "card" ? "16px 16px" : "24px 24px",
    imageRendering: "pixelated",
  };

  if (variant === "card") {
    return (
      <div
        className="pointer-events-none absolute inset-0 z-10 flex flex-col items-center justify-center overflow-hidden"
        role="progressbar"
        aria-label={`${label} ${pct}%`}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={pct}
      >
        <div
          className="absolute inset-0 bg-background/85 backdrop-blur-xs"
          style={veilStyle}
          aria-hidden="true"
        />
        <div className="relative flex flex-col items-center gap-1.5 rounded-lg border border-border/80 bg-background/90 px-3 py-2 backdrop-blur-md">
          <div className="flex items-center gap-2 text-xs font-medium text-foreground">
            <span>{label}</span>
            <span className="mono tnum text-muted-foreground">{pct}%</span>
          </div>
          <div className="h-1 w-28 overflow-hidden rounded-full bg-muted">
            <div
              className="h-full w-full origin-left bg-primary transition-transform duration-200 ease-out motion-reduce:transition-none"
              style={{ transform: `scaleX(${pct / 100})` }}
            />
          </div>
        </div>
      </div>
    );
  }

  return (
    <div
      className="pointer-events-none absolute inset-0 z-20 flex flex-col items-center justify-center overflow-hidden rounded-lg"
      role="progressbar"
      aria-label={`${label} ${pct}%`}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={pct}
    >
      <div
        className="absolute inset-0 bg-background/80 backdrop-blur-xs"
        style={veilStyle}
        aria-hidden="true"
      />
      <div className="relative flex w-64 flex-col gap-2 rounded-xl border border-border/80 bg-background/90 px-4 py-3.5 backdrop-blur-md">
        <div className="flex items-baseline justify-between gap-3">
          <span className="text-sm font-medium text-foreground">{label}</span>
          <span className="mono tnum text-sm font-semibold text-foreground">{pct}%</span>
        </div>
        <div className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
          <div
            className="h-full w-full origin-left bg-primary transition-transform duration-200 ease-out motion-reduce:transition-none"
            style={{ transform: `scaleX(${pct / 100})` }}
          />
        </div>
        <p className="text-2xs text-muted-foreground">
          Building smooth playback proxy · Export is ready now
        </p>
      </div>
    </div>
  );
}
