import { Bookmark, Download, Sparkles, Trash2, Upload } from "lucide-react";
import { type ChangeEvent, type FormEvent, useEffect, useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { deleteStudioPreset, listStudioPresets, saveStudioPreset } from "../../../lib/bridge";
import { errorText } from "../../../lib/dom";
import {
  exportTemplateJson,
  LAUNCH_TEMPLATES,
  type LaunchTemplate,
  parseImportedTemplate,
} from "../../../lib/launchTemplates";
import type { StudioPreset } from "../../../lib/types";
import { applyLook, lookOf } from "../styleLook";
import { type InspectorContext, InspectorGroup, InspNum } from "./InspectorGroup";

const NAME_MAX = 60;

type Status = { text: string; error?: boolean } | null;

function usePresets() {
  const [presets, setPresets] = useState<StudioPreset[] | null>(null);
  useEffect(() => {
    let live = true;
    listStudioPresets()
      .then((list) => live && setPresets(list))
      .catch(() => live && setPresets([]));
    return () => {
      live = false;
    };
  }, []);
  return [presets, setPresets] as const;
}

const byName = (a: StudioPreset, b: StudioPreset) =>
  a.name.localeCompare(b.name, undefined, { sensitivity: "base" });

/** Save this take's look by name, and give another take a saved look in one click. */
export function StylePresetsGroup({ project, edits }: InspectorContext) {
  const [presets, setPresets] = usePresets();
  const [draft, setDraft] = useState("");
  const [saving, setSaving] = useState(false);
  const [status, setStatus] = useState<Status>(null);
  const fileRef = useRef<HTMLInputElement>(null);
  const id = useId();
  if (project.demo_mode) return null;

  const applyTemplate = (tpl: LaunchTemplate) => {
    edits.updateProject(applyLook(project, { ...tpl.look, audio: lookOf(project).audio }));
    setStatus({ text: `Applied “${tpl.name}”. Undo puts the old look back.` });
  };

  const exportTemplate = () => {
    const label = draft.trim() || project.title || "reaper-template";
    const json = exportTemplateJson(label, lookOf(project));
    const blob = new Blob([json], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `${
      label
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, "-")
        .replace(/^-|-$/g, "") || "template"
    }.reaper-template.json`;
    a.click();
    window.setTimeout(() => URL.revokeObjectURL(url), 1000);
    setStatus({ text: `Exported “${label}” template JSON.` });
  };

  const onImportFile = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    try {
      const text = await file.text();
      const imported = parseImportedTemplate(text, lookOf(project));
      edits.updateProject(applyLook(project, imported.look));
      setStatus({
        text: `Imported ${imported.source === "capcut" ? "CapCut" : "Reaper"} template “${imported.name}”.`,
      });
    } catch (err) {
      setStatus({ text: errorText(err, "Couldn’t import that template JSON."), error: true });
    }
  };

  const save = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const name = draft.trim();
    if (!name) return;
    setSaving(true);
    try {
      const saved = await saveStudioPreset(name, lookOf(project));
      setPresets((cur) => [...(cur ?? []), saved].toSorted(byName));
      setDraft("");
      setStatus({ text: `Saved “${saved.name}”.` });
    } catch (err) {
      setStatus({ text: errorText(err, "Couldn’t save the preset. Try again."), error: true });
    } finally {
      setSaving(false);
    }
  };

  const apply = (preset: StudioPreset) => {
    edits.updateProject(applyLook(project, preset.look));
    setStatus({ text: `Applied “${preset.name}”. Undo puts the old look back.` });
  };

  const remove = async (preset: StudioPreset) => {
    try {
      await deleteStudioPreset(preset.id);
      setPresets((cur) => (cur ?? []).filter((p) => p.id !== preset.id));
      setStatus({ text: `Deleted “${preset.name}”.` });
    } catch (err) {
      setStatus({ text: errorText(err, "Couldn’t delete the preset. Try again."), error: true });
    }
  };

  return (
    <InspectorGroup
      title="Style presets"
      aside={presets?.length ? <InspNum>{presets.length}</InspNum> : undefined}
    >
      <p className="insp-note">
        Backdrop, frame, format, cursor, caption style, camera look and audio clean-up. Never this
        take’s cuts, captions, music or narration.
      </p>
      <div className="ve-stack">
        <span className="insp-meta flex items-center gap-1">
          <Sparkles className="size-3" strokeWidth={1.75} />
          Launch templates
        </span>
        <ul className="insp-list" aria-label="Built-in launch templates">
          {LAUNCH_TEMPLATES.map((tpl) => (
            <li key={tpl.id}>
              <button
                type="button"
                className="insp-list-row w-full"
                aria-label={`Apply ${tpl.name} template`}
                onClick={() => applyTemplate(tpl)}
              >
                <span className="flex min-w-0 flex-1 flex-col text-left">
                  <span className="truncate font-medium text-ink-1">{tpl.name}</span>
                  <span className="truncate text-2xs text-ink-3">{tpl.tagline}</span>
                </span>
                <span className="text-ink-3">Apply</span>
              </button>
            </li>
          ))}
        </ul>
      </div>
      <div className="flex gap-1.5">
        <Button type="button" variant="secondary" className="flex-1" onClick={exportTemplate}>
          <Download data-icon="inline-start" strokeWidth={1.75} />
          Export JSON
        </Button>
        <Button
          type="button"
          variant="secondary"
          className="flex-1"
          onClick={() => fileRef.current?.click()}
        >
          <Upload data-icon="inline-start" strokeWidth={1.75} />
          Import / CapCut
        </Button>
        <input
          ref={fileRef}
          type="file"
          accept=".json,application/json"
          className="hidden"
          onChange={(e) => void onImportFile(e)}
        />
      </div>
      <form className="flex flex-col gap-1.5" onSubmit={(e) => void save(e)}>
        <label htmlFor={id} className="sfield-label">
          Save this look as
        </label>
        <div className="flex gap-1.5">
          <input
            id={id}
            value={draft}
            maxLength={NAME_MAX}
            onChange={(e) => setDraft(e.target.value)}
            placeholder="Product demo"
            autoComplete="off"
            className="h-7.5 min-w-0 flex-1 rounded-md bg-well px-2.5 text-xs text-ink-1 inset-ring inset-ring-line outline-none placeholder:text-ink-4 focus-visible:inset-ring-line-strong focus-visible:ring-3 focus-visible:ring-ring/50"
          />
          <Button
            type="submit"
            variant="secondary"
            className="min-w-20"
            disabled={saving || !draft.trim()}
          >
            {saving ? (
              <Spinner data-icon="inline-start" />
            ) : (
              <Bookmark data-icon="inline-start" strokeWidth={1.75} />
            )}
            Save
          </Button>
        </div>
      </form>
      {presets && presets.length > 0 && (
        <ul className="insp-list" aria-label="Saved presets">
          {presets.map((p) => (
            <li key={p.id} className="flex items-center gap-1">
              <button
                type="button"
                className="insp-list-row flex-1"
                aria-label={`Apply ${p.name}`}
                onClick={() => apply(p)}
              >
                <span className="min-w-0 flex-1 truncate">{p.name}</span>
                <span className="text-ink-3">Apply</span>
              </button>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Delete ${p.name}`}
                onClick={() => void remove(p)}
              >
                <Trash2 strokeWidth={1.75} />
              </Button>
            </li>
          ))}
        </ul>
      )}
      <p
        className={status?.error ? "insp-note text-danger-ink" : "insp-note"}
        role="status"
        hidden={!status}
      >
        {status?.text}
      </p>
    </InspectorGroup>
  );
}
