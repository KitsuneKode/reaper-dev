import { Check, Copy, RefreshCw, ScanText, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Hint } from "../../components/hint";

interface OcrTextPanelProps {
  text: string;
  busy: boolean;
  onRescan: () => void;
  onClose: () => void;
  onCopied: (msg: string) => void;
}

export function OcrTextPanel({ text, busy, onRescan, onClose, onCopied }: OcrTextPanelProps) {
  const areaRef = useRef<HTMLTextAreaElement>(null);
  const [selection, setSelection] = useState("");
  const [copiedMode, setCopiedMode] = useState<"selection" | "all" | null>(null);

  useEffect(() => {
    if (!copiedMode) return;
    const t = window.setTimeout(() => setCopiedMode(null), 1600);
    return () => window.clearTimeout(t);
  }, [copiedMode]);

  const syncSelection = () => {
    const el = areaRef.current;
    if (!el) return;
    const picked = el.value.slice(el.selectionStart, el.selectionEnd);
    setSelection(picked);
  };

  const copyText = async (mode: "selection" | "all") => {
    const payload = mode === "selection" && selection.length > 0 ? selection : text;
    if (!payload) return;
    try {
      await navigator.clipboard.writeText(payload);
      setCopiedMode(mode);
      onCopied(
        mode === "selection" && selection.length > 0
          ? `Copied ${payload.length.toLocaleString()} selected characters`
          : `Copied all ${payload.length.toLocaleString()} characters`,
      );
    } catch {
      const el = areaRef.current;
      if (el) {
        el.focus();
        if (mode === "all") el.select();
        document.execCommand("copy");
        setCopiedMode(mode);
      }
    }
  };

  const lineCount = text ? text.split(/\r?\n/).filter((l) => l.trim().length > 0).length : 0;
  const hasSelection = selection.length > 0;

  return (
    <section className="ocr-sheet" aria-label="Recognized screenshot text">
      <div className="ocr-sheet-head">
        <div className="ocr-sheet-title">
          <ScanText
            className="size-3.5 shrink-0 text-ink-2"
            strokeWidth={1.75}
            aria-hidden="true"
          />
          <strong>Text</strong>
          <span className="ocr-sheet-meta tnum">
            {text.length.toLocaleString()} chars · {lineCount} {lineCount === 1 ? "line" : "lines"}
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          <Hint label="Re-scan screenshot text" side="bottom">
            <Button
              variant="ghost"
              size="icon-sm"
              disabled={busy}
              aria-label="Re-scan text"
              onClick={onRescan}
            >
              {busy ? <Spinner /> : <RefreshCw strokeWidth={1.75} />}
            </Button>
          </Hint>
          <Hint label="Close text panel (Esc)" side="bottom">
            <Button variant="ghost" size="icon-sm" aria-label="Close text panel" onClick={onClose}>
              <X strokeWidth={1.75} />
            </Button>
          </Hint>
        </div>
      </div>

      <textarea
        ref={areaRef}
        readOnly
        value={text}
        aria-label="Recognized text — select any part to copy"
        spellCheck={false}
        className="ocr-sheet-area"
        onSelect={syncSelection}
        onKeyUp={syncSelection}
        onMouseUp={syncSelection}
      />

      <div className="ocr-sheet-foot">
        <span className="ocr-sheet-hint truncate">
          {hasSelection
            ? `${selection.length.toLocaleString()} selected`
            : "Highlight any part or copy all"}
        </span>
        <div className="flex shrink-0 items-center gap-1.5">
          {hasSelection && (
            <Button size="sm" onClick={() => void copyText("selection")}>
              {copiedMode === "selection" ? (
                <Check data-icon="inline-start" strokeWidth={1.9} />
              ) : (
                <Copy data-icon="inline-start" strokeWidth={1.75} />
              )}
              {copiedMode === "selection" ? "Copied" : "Copy selection"}
            </Button>
          )}
          <Button
            variant={hasSelection ? "secondary" : "default"}
            size="sm"
            onClick={() => void copyText("all")}
          >
            {copiedMode === "all" ? (
              <Check data-icon="inline-start" strokeWidth={1.9} />
            ) : (
              <Copy data-icon="inline-start" strokeWidth={1.75} />
            )}
            {copiedMode === "all" ? "Copied" : "Copy all"}
          </Button>
        </div>
      </div>
    </section>
  );
}
