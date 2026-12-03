import { type RefObject, useCallback, useRef, useState } from "react";
import type { EditorNote } from "../../hooks/useEditorNote";
import { exportPngBlob } from "../../lib/bridge";
import { errorText } from "../../lib/dom";
import { fileName, isAbsolutePath } from "../../lib/files";
import { ocrScreenshot, safeFileName } from "../../lib/shotActions";
import type { ScreenshotProject } from "../../lib/types";
import { encodeShotPng, prepareShot, type ShotSource } from "../shotRender";

export type ShotTask = "copy" | "save" | "ocr";

interface ExportDeps {
  projectRef: RefObject<ScreenshotProject>;
  source: ShotSource | null;
  onChange: (next: ScreenshotProject) => void;
  onBack: () => void;
  notify: (note: EditorNote) => void;
}

export function useShotExport({ projectRef, source, onChange, onBack, notify }: ExportDeps) {
  const [busy, setBusy] = useState<ShotTask | null>(null);
  const busyRef = useRef(false);
  const flash = notify;

  const exportImage = useCallback(
    async (copy: boolean, closeAfter = false) => {
      if (busyRef.current) return;
      const p = projectRef.current;
      if (p.image_path && !source) {
        flash({ text: "Image is still loading", error: true });
        return;
      }
      busyRef.current = true;
      setBusy(copy ? "copy" : "save");
      try {
        const png = await encodeShotPng(await prepareShot(p, source));
        performance.mark("reaper:shot-encoded");
        const name = `${safeFileName(p.title || p.id, p.id)}.png`;
        const res = await exportPngBlob(png, name, copy);
        performance.mark("reaper:shot-exported");
        const cur = projectRef.current;
        if (isAbsolutePath(res.path) && res.path !== cur.picture_path)
          onChange({ ...cur, picture_path: res.path });
        if (res.copied) flash({ text: "Copied to clipboard" });
        else flash({ text: `Saved ${fileName(res.path) || "PNG"}`, revealPath: res.path });
        if (closeAfter && res.copied) onBack();
      } catch (err) {
        flash({ text: errorText(err, "Export failed"), error: true });
      } finally {
        busyRef.current = false;
        setBusy(null);
      }
    },
    [flash, source, onBack, onChange, projectRef],
  );

  const recognizeText = useCallback(async () => {
    if (busyRef.current) return;
    const p = projectRef.current;
    if (!p.image_path) {
      flash({ text: "OCR runs on captured screenshots", error: true });
      return;
    }
    busyRef.current = true;
    setBusy("ocr");
    try {
      const res = await ocrScreenshot(p, source);
      if (!res.text) {
        flash({ text: "No text detected" });
        return;
      }
      const cur = projectRef.current;
      if (res.text !== cur.ocr_text) onChange({ ...cur, ocr_text: res.text });
      flash({ text: `Copied ${res.text.length.toLocaleString()} characters of text` });
    } catch (err) {
      flash({ text: errorText(err, "OCR failed"), error: true });
    } finally {
      busyRef.current = false;
      setBusy(null);
    }
  }, [flash, source, onChange, projectRef]);

  return { busy, flash, exportImage, recognizeText };
}

export type ShotExport = ReturnType<typeof useShotExport>;
