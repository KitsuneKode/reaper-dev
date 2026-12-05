import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { markSeen, type TourName, TOURS, type TourStep } from "../lib/tours";

const PAD = 6;
const GAP = 12;
const CARD_W = 300;

/** A sheet, dialog or the command menu: any of these opening ends the tour. */
const MODAL =
  '[data-slot="dialog-content"], [data-slot="sheet-content"], [data-slot="alert-dialog-content"]';

/** A menu opened over the tour keeps Esc and the arrows for itself. */
const OPEN_MENU = '[role="menu"][data-open]';

const focusOnMount = (el: HTMLButtonElement | null) => el?.focus({ preventScroll: true });

function findTarget(step: TourStep): HTMLElement | null {
  if (!step.target) return null;
  const el = document.querySelector<HTMLElement>(`[data-tour="${step.target}"]`);
  if (el && getComputedStyle(el).display === "contents") {
    return el.firstElementChild instanceof HTMLElement ? el.firstElementChild : null;
  }
  return el;
}

function visibleSteps(name: TourName): TourStep[] {
  return TOURS[name].filter((s) => s.target === null || findTarget(s));
}

interface Placement {
  spot: { left: number; top: number; width: number; height: number } | null;
  card: { left: number; top: number };
}

function place(target: HTMLElement | null, cardH: number): Placement {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  if (!target) {
    return { spot: null, card: { left: (vw - CARD_W) / 2, top: Math.max(16, (vh - cardH) / 2) } };
  }
  const r = target.getBoundingClientRect();
  const spot = {
    left: r.left - PAD,
    top: r.top - PAD,
    width: r.width + PAD * 2,
    height: r.height + PAD * 2,
  };
  const below = spot.top + spot.height + GAP;
  const top = below + cardH <= vh - 16 ? below : Math.max(16, spot.top - GAP - cardH);
  const left = Math.min(Math.max(16, r.left + r.width / 2 - CARD_W / 2), vw - CARD_W - 16);
  return { spot, card: { left, top } };
}

/**
 * A short walkthrough of `name`, seen once it shows. Opening a sheet or dialog ends it
 * (the app ends it when the screen changes), and the command menu replays it.
 */
export function Tour({ name, onClose }: { name: TourName; onClose: () => void }) {
  const [steps] = useState(() => visibleSteps(name));
  const [index, setIndex] = useState(0);
  const [layout, setLayout] = useState<Placement | null>(null);
  const cardRef = useRef<HTMLElement>(null);
  const step = steps[index];

  const finish = useCallback(() => {
    markSeen(name);
    onClose();
  }, [name, onClose]);

  useLayoutEffect(() => {
    if (!step) return;
    let frame = 0;
    const update = () => {
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        const h = cardRef.current?.offsetHeight ?? 160;
        setLayout(place(findTarget(step), h));
      });
    };
    findTarget(step)?.scrollIntoView({ block: "nearest", inline: "nearest" });
    update();
    window.addEventListener("resize", update);
    window.addEventListener("scroll", update, true);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("resize", update);
      window.removeEventListener("scroll", update, true);
    };
  }, [step]);

  useEffect(() => {
    markSeen(name);
  }, [name]);

  useEffect(() => {
    const check = () => {
      if (document.querySelector(MODAL)) finish();
    };
    check();
    const watch = new MutationObserver(check);
    watch.observe(document.body, { childList: true, subtree: true });
    return () => watch.disconnect();
  }, [finish]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (document.querySelector(OPEN_MENU)) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        finish();
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        e.stopPropagation();
        setIndex((i) => Math.min(i + 1, steps.length - 1));
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        e.stopPropagation();
        setIndex((i) => Math.max(0, i - 1));
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [finish, steps.length]);

  if (!step) return null;
  const last = index === steps.length - 1;
  return (
    <div className="tour" role="presentation" data-key-owner>
      {layout?.spot ? (
        <div
          className="tour-spot"
          style={{
            left: layout.spot.left,
            top: layout.spot.top,
            width: layout.spot.width,
            height: layout.spot.height,
          }}
        />
      ) : (
        <div className="tour-scrim" />
      )}
      <aside
        ref={cardRef}
        key={index}
        className="tour-card"
        aria-labelledby="tour-title"
        aria-describedby="tour-body"
        style={{
          left: layout?.card.left ?? -9999,
          top: layout?.card.top ?? -9999,
          width: CARD_W,
        }}
      >
        <p className="tour-count tnum">
          {index + 1} of {steps.length}
        </p>
        <h2 id="tour-title" className="tour-title">
          {step.title}
        </h2>
        <p id="tour-body" className="tour-body">
          {step.body}
        </p>
        <div className="tour-actions">
          <Button variant="ghost" size="sm" onClick={finish}>
            Skip
          </Button>
          <span className="tour-hint">
            <Kbd>←</Kbd>
            <Kbd>→</Kbd>
          </span>
          {index > 0 && (
            <Button variant="secondary" size="sm" onClick={() => setIndex(index - 1)}>
              Back
            </Button>
          )}
          <Button
            ref={focusOnMount}
            size="sm"
            onClick={() => (last ? finish() : setIndex(index + 1))}
          >
            {last ? "Done" : "Next"}
          </Button>
        </div>
      </aside>
    </div>
  );
}
