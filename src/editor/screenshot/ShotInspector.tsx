import { Trash2 } from "lucide-react";
import { RulerCropper } from "../../components/RulerCropper";
import { Button } from "@/components/ui/button";
import { Kbd, KbdGroup } from "@/components/ui/kbd";
import { cn } from "@/lib/utils";
import { Section, SegmentedControl, SliderField, SwitchRow } from "../../components/fields";
import { Hint } from "../../components/hint";
import { BACKDROP_PRESETS, backdropCss, backdropOf } from "../../lib/presets";
import type { AnnotationItem, FrameStyle, ScreenshotProject, TextFace } from "../../lib/types";
import { isPill, type RedactStyle, redactStyleOf, textFace } from "../annotations";
import { COLORS, REDACT_OPTIONS, SHOT_SHORTCUTS, STROKES, TEXT_FACES } from "./constants";
import { cropOrNull } from "./geometry";

export interface MarkStyle {
  color: string;
  strokeWidth: number;
  redactStyle: RedactStyle;
  textFace: TextFace;
  textPill: boolean;
  setColor: (c: string) => void;
  setStrokeWidth: (w: number) => void;
  setRedactStyle: (s: RedactStyle) => void;
  setTextFace: (f: TextFace) => void;
  setTextPill: (p: boolean) => void;
}

interface ShotInspectorProps {
  project: ScreenshotProject;
  selected: AnnotationItem | null;
  style: MarkStyle;
  onChange: (next: ScreenshotProject) => void;
  onPatchSelected: (patch: Partial<AnnotationItem>) => void;
  onDeleteSelected: () => void;
}

function TextRows({
  selected,
  style,
  onPatchSelected,
}: Pick<ShotInspectorProps, "selected" | "style" | "onPatchSelected">) {
  const text = selected?.kind === "text" ? selected : null;
  return (
    <>
      <div className="row">
        <span>Text</span>
        <SegmentedControl<TextFace>
          label="Text face"
          size="xs"
          value={text ? textFace(text) : style.textFace}
          onChange={(v) => {
            style.setTextFace(v);
            if (text) onPatchSelected({ font: v });
          }}
          options={TEXT_FACES}
        />
      </div>
      <SwitchRow
        label="Text on a pill"
        checked={text ? isPill(text) : style.textPill}
        onChange={(v) => {
          style.setTextPill(v);
          if (text) onPatchSelected({ pill: v });
        }}
      />
    </>
  );
}

function MarksSection({
  project,
  selected,
  style,
  onPatchSelected,
  onDeleteSelected,
}: Pick<
  ShotInspectorProps,
  "project" | "selected" | "style" | "onPatchSelected" | "onDeleteSelected"
>) {
  const redactValue = selected?.kind === "blur" ? redactStyleOf(selected) : style.redactStyle;
  const activeColor = selected && selected.kind !== "blur" ? selected.color : style.color;
  const activeStroke = selected ? selected.stroke_width : style.strokeWidth;
  return (
    <Section
      title="Marks"
      aside={
        <Hint label="Delete mark" keys={["⌫"]}>
          <Button
            variant="destructive"
            size="icon-sm"
            className={cn(!selected && "invisible pointer-events-none")}
            tabIndex={selected ? 0 : -1}
            aria-hidden={!selected}
            aria-label="Delete mark"
            onClick={onDeleteSelected}
          >
            <Trash2 strokeWidth={1.75} />
          </Button>
        </Hint>
      }
    >
      <div className="row">
        <span>Color</span>
        <div className="flex items-center gap-2" role="radiogroup" aria-label="Color">
          {COLORS.map((c) => (
            <Hint key={c.value} label={c.label}>
              <button
                type="button"
                role="radio"
                aria-checked={activeColor === c.value}
                aria-label={c.label}
                className="dot-swatch size-4"
                style={{ background: c.value }}
                onClick={() => {
                  style.setColor(c.value);
                  if (selected && selected.kind !== "blur") onPatchSelected({ color: c.value });
                }}
              />
            </Hint>
          ))}
        </div>
      </div>
      <div className="row">
        <span>Stroke</span>
        <SegmentedControl
          label="Stroke"
          size="xs"
          value={activeStroke}
          onChange={(v) => {
            style.setStrokeWidth(v);
            if (selected) onPatchSelected({ stroke_width: v });
          }}
          options={STROKES}
        />
      </div>
      <div className="row">
        <span>Redact</span>
        <SegmentedControl<RedactStyle>
          label="Redaction"
          size="xs"
          value={redactValue}
          onChange={(v) => {
            style.setRedactStyle(v);
            if (selected?.kind === "blur") onPatchSelected({ redact_style: v, text: v });
          }}
          options={REDACT_OPTIONS}
        />
      </div>
      {project.baked_redactions && (
        <p className="m-0 text-2xs text-ink-3">
          Redactions made in Quick Annotate are part of this picture. They can’t be moved or
          removed.
        </p>
      )}
      <TextRows selected={selected} style={style} onPatchSelected={onPatchSelected} />
    </Section>
  );
}

function AppearanceSection({
  project,
  onChange,
}: Pick<ShotInspectorProps, "project" | "onChange">) {
  const updateFrame = (patch: Partial<FrameStyle>) =>
    onChange({ ...project, frame: { ...project.frame, ...patch } });
  return (
    <Section title="Appearance">
      <div className="grid grid-cols-4 gap-2" role="radiogroup" aria-label="Background">
        {BACKDROP_PRESETS.map((b) => (
          <Hint key={b.preset_id} label={b.label}>
            <button
              type="button"
              role="radio"
              aria-checked={project.backdrop.preset_id === b.preset_id}
              aria-label={b.label}
              className="swatch"
              style={{ background: backdropCss(b) }}
              onClick={() =>
                onChange({ ...project, backdrop: backdropOf(b, project.backdrop.halftone) })
              }
            />
          </Hint>
        ))}
      </div>
      <SwitchRow
        label="Halftone texture"
        checked={Boolean(project.backdrop.halftone)}
        onChange={(v) => onChange({ ...project, backdrop: { ...project.backdrop, halftone: v } })}
      />
      <SliderField
        label="Padding"
        min={0}
        max={240}
        step={2}
        value={project.frame.padding}
        onChange={(v) => updateFrame({ padding: v })}
        format={(v) => `${v}px`}
      />
      <SliderField
        label="Corners"
        min={0}
        max={48}
        value={project.frame.radius}
        onChange={(v) => updateFrame({ radius: v })}
        format={(v) => `${v}px`}
      />
      <SliderField
        label="Shadow"
        min={0}
        max={1}
        step={0.01}
        value={project.frame.shadow}
        onChange={(v) => updateFrame({ shadow: v })}
        format={(v) => `${Math.round(v * 100)}%`}
      />
    </Section>
  );
}

function ShortcutsSection() {
  return (
    <Section title="Shortcuts">
      <ul className="m-0 flex list-none flex-col gap-1.5 p-0">
        {SHOT_SHORTCUTS.map(([label, keys]) => (
          <li key={label} className="row">
            <span>{label}</span>
            <KbdGroup className={keys.length > 5 ? "grid grid-cols-5" : "flex-wrap justify-end"}>
              {keys.map((k) => (
                <Kbd key={k}>{k}</Kbd>
              ))}
            </KbdGroup>
          </li>
        ))}
      </ul>
    </Section>
  );
}

export function ShotInspector({
  project,
  selected,
  style,
  onChange,
  onPatchSelected,
  onDeleteSelected,
}: ShotInspectorProps) {
  const crop = project.crop;
  return (
    <aside
      className="card scroll-y flex min-h-0 w-full flex-1 flex-col lg:w-70 lg:flex-none lg:shrink-0"
      aria-label="Inspector"
      data-key-scope="inspector"
    >
      <MarksSection
        project={project}
        selected={selected}
        style={style}
        onPatchSelected={onPatchSelected}
        onDeleteSelected={onDeleteSelected}
      />
      <Section title="Crop">
        <RulerCropper
          label="Framing"
          shape="rect"
          value={{ zoom: crop?.zoom ?? 1, x: crop?.x ?? 0, y: crop?.y ?? 0 }}
          onChange={(c) => onChange({ ...project, crop: cropOrNull(c) })}
        />
      </Section>
      <AppearanceSection project={project} onChange={onChange} />
      <ShortcutsSection />
    </aside>
  );
}
