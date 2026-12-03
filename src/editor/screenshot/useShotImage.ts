import { useEffect, useState } from "react";
import type { RedactionCells } from "../annotations";
import { loadShotSource, readyRedactionCells, redactionCellsFor, type ShotSource } from "../shotRender";

/** The screenshot decoded off the main thread, or null until it can be drawn in one go. */
export function useShotImage(src: string | null): ShotSource | null {
  const [loaded, setLoaded] = useState<{ src: string; image: ShotSource } | null>(null);

  useEffect(() => {
    if (!src) return;
    let active = true;
    let image: ShotSource | null = null;
    loadShotSource(src).then(
      (decoded) => {
        image = decoded;
        if (active) setLoaded({ src, image: decoded });
        else if (decoded instanceof ImageBitmap) decoded.close();
      },
      () => {
        if (active) setLoaded(null);
      },
    );
    return () => {
      active = false;
      if (image instanceof ImageBitmap) image.close();
    };
  }, [src]);

  return loaded && loaded.src === src ? loaded.image : null;
}

/** The redaction cells of the source, built once it decodes, so a new redaction paints at once. */
export function useRedactionCells(
  source: ShotSource | null,
  W: number,
  H: number,
): RedactionCells | null {
  const [built, setBuilt] = useState<{ source: ShotSource; key: string; cells: RedactionCells } | null>(
    null,
  );
  const key = `${W}x${H}`;
  useEffect(() => {
    if (!source) return;
    let active = true;
    void redactionCellsFor(source, W, H).then((cells) => {
      if (active) setBuilt({ source, key: `${W}x${H}`, cells });
    });
    return () => {
      active = false;
    };
  }, [source, W, H]);
  if (built && built.source === source && built.key === key) return built.cells;
  return readyRedactionCells(source, W, H);
}
