import { type RefObject, useCallback, useRef, useState } from "react";
import type { EditorNote } from "../../hooks/useEditorNote";
import { exportPngBlob } from "../../lib/bridge";
import { errorText } from "../../lib/dom";
import { fileName, isAbsolutePath } from "../../lib/files";
import { ocrScreenshot, safeFileName } from "../../lib/shotActions";
import type { ScreenshotProject } from "../../lib/types";
import { encodeShotPng, prepareShot, type ShotSource } from "../shotRender";
import type { ShotImageState } from "./useShotImage";

export type ShotTask = "copy" | "save" | "ocr";

interface ExportDeps {
  projectRef: RefObject<ScreenshotProject>;
  source: ShotSource | null;
  imageState: ShotImageState;
  onChange: (next: ScreenshotProject) => void;
  onBack: () => void;
  notify: (note: EditorNote) => void;
}

export const MISSING_SHOT = "Original screenshot unavailable. Retry loading it, then copy or save.";

export function useShotExport({
  projectRef,
  source,
  imageState,
  onChange,
  onBack,
  notify,
}: ExportDeps) {
  const [busy, setBusy] = useState<ShotTask | null>(null);
  const [ocrOpen, setOcrOpen] = useState(false);
  const busyRef = useRef(false);
  const flash = notify;

  const exportImage = useCallback(
    async (copy: boolean, closeAfter = false) => {
      if (busyRef.current) return;
      const p = projectRef.current;
      if (p.image_path && !source) {
        flash(
          imageState === "failed"
            ? { text: MISSING_SHOT, error: true }
            : { text: "The screenshot is still loading. Try again in a moment." },
        );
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
        flash({ text: errorText(err, "Couldn’t save the screenshot. Try again."), error: true });
      } finally {
        busyRef.current = false;
        setBusy(null);
      }
    },
    [flash, source, imageState, onBack, onChange, projectRef],
  );

  const recognizeText = useCallback(
    async (force = false) => {
      if (busyRef.current) return;
      const p = projectRef.current;
      if (!force && p.ocr_text) {
        setOcrOpen((v) => !v);
        return;
      }
      if (!p.image_path) {
        flash({
          text: "Text extraction works on screenshots you’ve taken. Take one to try it.",
          error: true,
        });
        return;
      }
      busyRef.current = true;
      setBusy("ocr");
      try {
        const res = await ocrScreenshot(p, source, false);
        if (!res.text) {
          flash({ text: "No text detected" });
          return;
        }
        const cur = projectRef.current;
        if (res.text !== cur.ocr_text) onChange({ ...cur, ocr_text: res.text });
        setOcrOpen(true);
      } catch (err) {
        flash({
          text: errorText(err, "Couldn’t read text from the screenshot. Try again."),
          error: true,
        });
      } finally {
        busyRef.current = false;
        setBusy(null);
      }
    },
    [flash, source, onChange, projectRef],
  );

  return {
    busy,
    flash,
    exportImage,
    recognizeText,
    ocrOpen,
    setOcrOpen,
    imageReady: imageState === "ready",
  };
}

export type ShotExport = ReturnType<typeof useShotExport>;
