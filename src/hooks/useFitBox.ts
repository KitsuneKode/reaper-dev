import { type RefObject, useLayoutEffect, useState } from "react";
import { type Box, fitBox } from "../lib/geometry";

export type InsetFor = (el: HTMLElement, width: number) => number;

export function useFitBox(
  ref: RefObject<HTMLElement | null>,
  outW: number,
  outH: number,
  insetFor: InsetFor,
): Box {
  const [box, setBox] = useState<Box>({ w: 0, h: 0 });
  const [dpr, setDpr] = useState(() =>
    typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1,
  );

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      const inset = insetFor(el, r.width);
      const next = fitBox(
        Math.max(40, r.width - inset),
        Math.max(40, r.height - inset),
        outW / outH,
      );
      setBox((prev) => (prev.w === next.w && prev.h === next.h ? prev : next));
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    const mql =
      typeof window.matchMedia === "function"
        ? window.matchMedia(`(resolution: ${dpr}dppx)`)
        : null;
    const onDprChange = () => setDpr(window.devicePixelRatio || 1);
    mql?.addEventListener("change", onDprChange);
    return () => {
      ro.disconnect();
      mql?.removeEventListener("change", onDprChange);
    };
  }, [ref, outW, outH, insetFor, dpr]);

  return box;
}
