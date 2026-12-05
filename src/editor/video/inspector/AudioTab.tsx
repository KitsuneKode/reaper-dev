import { Captions, Download, FolderOpen, Music, Plus, Trash2, Wand2, X } from "lucide-react";
import { type FormEvent, useCallback, useId, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { SegmentedControl, SliderField, SwitchRow } from "../../../components/fields";
import { Hint } from "../../../components/hint";
import { pickAudioFile } from "../../../lib/bridge";
import { fileName } from "../../../lib/files";
import { formatTimecode } from "../../../lib/spring";
import {
  type CaptionPosition,
  type CaptionPreset,
  DEFAULT_CAPTION_STYLE,
} from "../../../lib/types";
import { type InspectorContext, InspectorGroup, InspNum } from "./InspectorGroup";
import { formatLevel } from "../duckShape";
import { DuckControls, MixReadout } from "./MixMastering";
import { TranscriptPanel } from "./TranscriptPanel";
import { retimeCueText } from "../../../lib/captionText";
import type { CaptionCue } from "../../../lib/types";

const CAPTION_POSITIONS: { value: CaptionPosition; label: string }[] = [
  { value: "bottom", label: "Bottom" },
  { value: "center", label: "Center" },
  { value: "top", label: "Top" },
];

const CAPTION_PRESETS: { value: CaptionPreset; label: string }[] = [
  { value: "pill", label: "Pill" },
  { value: "karaoke", label: "Karaoke" },
  { value: "bold", label: "Bold" },
  { value: "outline", label: "Outline" },
  { value: "minimal", label: "Minimal" },
];

const percent = (v: number) => `${Math.round(v * 100)}%`;
const CAPTION_PREVIEW = 12;
const NEW_CAPTION_MS = 2000;

function CleanupGroup({ view, edits }: InspectorContext) {
  const mix = view.audioMix;
  return (
    <InspectorGroup
      title="Clean up"
      aside={
        <InspNum strong={mix.normalize_lufs}>
          {mix.normalize_lufs ? `${mix.target_lufs} LUFS` : "Raw"}
        </InspNum>
      }
    >
      <SwitchRow
        label="Voice denoise"
        hint="RNNoise on the mic track"
        checked={mix.denoise_mic}
        onChange={(v) => edits.updateAudioMix({ denoise_mic: v })}
      />
      <SwitchRow
        label="80 Hz rumble filter"
        hint="Removes desk thumps and hum"
        checked={mix.highpass_mic}
        onChange={(v) => edits.updateAudioMix({ highpass_mic: v })}
      />
      <SwitchRow
        label="Normalize loudness"
        hint="−16 LUFS, the podcast standard"
        checked={mix.normalize_lufs}
        onChange={(v) => edits.updateAudioMix({ normalize_lufs: v })}
      />
    </InspectorGroup>
  );
}

function LevelsGroup({ view, edits }: InspectorContext) {
  const mix = view.audioMix;
  return (
    <InspectorGroup title="Levels">
      <SliderField
        label="Mic level"
        min={0}
        max={2}
        step={0.05}
        value={mix.mic_gain}
        onChange={(v) => edits.updateAudioMix({ mic_gain: v })}
        format={percent}
      />
      <SliderField
        label="System level"
        min={0}
        max={2}
        step={0.05}
        value={mix.system_gain}
        onChange={(v) => edits.updateAudioMix({ system_gain: v })}
        format={percent}
      />
    </InspectorGroup>
  );
}

function MusicPathForm({ onAdd }: { onAdd: (path: string) => void }) {
  const [draft, setDraft] = useState("");
  const [invalid, setInvalid] = useState(false);
  const [browsing, setBrowsing] = useState(false);
  const [noPicker, setNoPicker] = useState(false);
  const id = useId();
  const errorId = `${id}-error`;
  const hintId = `${id}-hint`;
  const typed = Boolean(draft.trim());
  const submit = (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    const path = draft.trim();
    if (!path.startsWith("/")) {
      setInvalid(true);
      return;
    }
    onAdd(path);
    setDraft("");
  };
  const browse = async () => {
    setBrowsing(true);
    const picked = await pickAudioFile();
    setBrowsing(false);
    setNoPicker(!picked.supported);
    if (picked.path) onAdd(picked.path);
  };
  const describedBy = [invalid && errorId, noPicker && hintId].filter(Boolean).join(" ");
  return (
    <form className="flex flex-col gap-1.5" onSubmit={submit}>
      <label htmlFor={id} className="sfield-label">
        Music file
      </label>
      <div className="flex gap-1.5">
        <input
          id={id}
          value={draft}
          onChange={(e) => {
            setDraft(e.target.value);
            setInvalid(false);
          }}
          placeholder="/path/to/track.mp3"
          spellCheck={false}
          autoComplete="off"
          aria-invalid={invalid || undefined}
          aria-describedby={describedBy || undefined}
          className="h-7.5 min-w-0 flex-1 rounded-md bg-well px-2.5 text-xs text-ink-1 inset-ring inset-ring-line outline-none placeholder:text-ink-4 focus-visible:inset-ring-line-strong focus-visible:ring-3 focus-visible:ring-ring/50 aria-invalid:inset-ring-danger"
        />
        {typed ? (
          <Button type="submit" variant="secondary" className="min-w-20">
            Add
          </Button>
        ) : (
          <Button
            type="button"
            variant="secondary"
            className="min-w-20"
            disabled={browsing}
            onClick={() => void browse()}
          >
            {browsing ? (
              <Spinner data-icon="inline-start" />
            ) : (
              <FolderOpen data-icon="inline-start" strokeWidth={1.75} />
            )}
            Browse…
          </Button>
        )}
      </div>
      {invalid && (
        <p id={errorId} className="insp-note text-danger-ink" role="alert">
          Use the full path to the file, starting with /.
        </p>
      )}
      {noPicker && !invalid && (
        <p id={hintId} className="insp-note">
          The file picker isn’t available here. Type the full path instead, like /path/to/track.mp3.
        </p>
      )}
    </form>
  );
}

function MusicGroup({ view, edits }: InspectorContext) {
  const mix = view.audioMix;
  const path = mix.music_path ?? "";
  const name = fileName(path);
  return (
    <InspectorGroup
      title="Music"
      aside={<InspNum strong={Boolean(name)}>{name ? percent(mix.music_gain) : "None"}</InspNum>}
    >
      {name ? (
        <div className="row">
          <span className="flex min-w-0 items-center gap-2">
            <Music className="size-3.5 shrink-0 text-ink-3" strokeWidth={1.75} aria-hidden="true" />
            <Hint label={path}>
              <span className="truncate">{name}</span>
            </Hint>
          </span>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={`Remove ${name}`}
            onClick={() => edits.updateAudioMix({ music_path: null })}
          >
            <X strokeWidth={1.75} />
          </Button>
        </div>
      ) : (
        <MusicPathForm onAdd={(music_path) => edits.updateAudioMix({ music_path })} />
      )}
      <SliderField
        label="Music level"
        min={0}
        max={1}
        step={0.05}
        value={mix.music_gain}
        disabled={!name}
        onChange={(v) => edits.updateAudioMix({ music_gain: v })}
        format={percent}
      />
      <SwitchRow
        label="Auto-duck music"
        hint="Lowers music while you talk"
        checked={mix.auto_duck_music}
        disabled={!name}
        onChange={(v) => edits.updateAudioMix({ auto_duck_music: v })}
      />
      {name && mix.auto_duck_music && <DuckControls mix={mix} onChange={edits.updateAudioMix} />}
      {name && <p className="insp-note">Master the studio mix below to hear it in the preview.</p>}
    </InspectorGroup>
  );
}

function StudioMixGroup({ project, tasks, monitor }: InspectorContext) {
  const last = tasks.mixLoudness;
  const current = Boolean(project.preview_audio_path) && last?.path === project.preview_audio_path;
  const loudness = current ? (last?.loudness ?? null) : null;
  return (
    <InspectorGroup
      title="Studio mix"
      aside={
        loudness ? (
          <InspNum strong>{formatLevel(loudness.integrated_lufs, "LUFS")}</InspNum>
        ) : undefined
      }
    >
      <p className="insp-note">
        Render a mastered preview with the chain above. Export uses the same mix.
      </p>
      <Button
        variant="secondary"
        className="w-full"
        aria-busy={tasks.mixing}
        onClick={() => (tasks.mixing ? tasks.cancelTask("mix") : void tasks.masterMix())}
      >
        {tasks.mixing ? (
          <Spinner data-icon="inline-start" />
        ) : (
          <Wand2 data-icon="inline-start" className="jiggle-icon" strokeWidth={1.75} />
        )}
        {tasks.mixing ? "Mastering… Stop" : "Master studio mix"}
      </Button>
      <MixReadout loudness={loudness} monitor={monitor} />
    </InspectorGroup>
  );
}

function PreviewGroup({ player }: InspectorContext) {
  const { muted, volume } = player;
  return (
    <InspectorGroup title="Preview" aside={<InspNum>{muted ? "Muted" : percent(volume)}</InspNum>}>
      <SliderField
        label="Volume"
        min={0}
        max={1}
        step={0.01}
        value={muted ? 0 : volume}
        onChange={(v) => player.setVolumeBoth(v)}
        format={percent}
      />
      <SwitchRow label="Mute preview" hint="M" checked={muted} onChange={player.toggleMute} />
    </InspectorGroup>
  );
}

function captionLabel(n: number): string {
  return n === 1 ? "caption" : "captions";
}

function generateLabel(transcribing: boolean, hasCaptions: boolean): string {
  if (transcribing) return "Transcribing… Stop";
  return hasCaptions ? "Regenerate captions" : "Generate local captions";
}

function GenerateCaptionsButton({
  tasks,
  hasCaptions,
}: {
  tasks: InspectorContext["tasks"];
  hasCaptions: boolean;
}) {
  return (
    <Button
      variant="secondary"
      className="w-full"
      aria-busy={tasks.transcribing}
      onClick={() =>
        tasks.transcribing ? tasks.cancelTask("transcribe") : void tasks.generateCaptions()
      }
    >
      {tasks.transcribing ? (
        <Spinner data-icon="inline-start" />
      ) : (
        <Captions data-icon="inline-start" strokeWidth={1.75} />
      )}
      {generateLabel(tasks.transcribing, hasCaptions)}
    </Button>
  );
}

function CaptionDraftCard({
  draft,
  current,
  tasks,
}: {
  draft: CaptionCue[];
  current: number;
  tasks: InspectorContext["tasks"];
}) {
  return (
    <div className="caption-draft" role="status">
      <p className="caption-draft-title">
        {draft.length} new {captionLabel(draft.length)} ready
      </p>
      <p className="insp-note">Your current captions and corrections stay until you choose.</p>
      {draft.slice(0, 2).map((c) => (
        <p key={c.id} className="caption-draft-line">
          <span className="mono tnum ink-3">{formatTimecode(c.start_ms)}</span> {c.text}
        </p>
      ))}
      <div className="flex gap-1.5">
        <Button size="sm" className="flex-1" onClick={tasks.acceptCaptionDraft}>
          Replace {current} {captionLabel(current)}
        </Button>
        <Button
          variant="secondary"
          size="sm"
          className="flex-1"
          onClick={tasks.discardCaptionDraft}
        >
          Keep current
        </Button>
      </div>
    </div>
  );
}

function CaptionsGroup({ project, edits, tasks, player }: InspectorContext) {
  const cues = project.captions ?? [];
  const capStyle = project.caption_style ?? DEFAULT_CAPTION_STYLE;
  const [showAll, setShowAll] = useState(false);
  const pendingFocus = useRef<string | null>(null);
  const visible = showAll ? cues : cues.slice(0, CAPTION_PREVIEW);
  const hidden = cues.length - visible.length;
  const updateCueText = (id: string, text: string) => {
    edits.updateProject(
      {
        captions: cues.map((c) =>
          c.id === id ? { ...c, text, words: retimeCueText(c, text) } : c,
        ),
      },
      `caption:${id}:text`,
    );
  };
  const removeCue = (id: string) => {
    edits.updateProject({ captions: cues.filter((c) => c.id !== id) });
  };
  const addCue = () => {
    const { trim } = project;
    const start = Math.max(trim.start_ms, Math.round(player.playheadRef.current));
    const next = cues.find((c) => c.start_ms > start)?.start_ms ?? trim.end_ms;
    const end = Math.min(trim.end_ms, next, start + NEW_CAPTION_MS);
    if (end <= start + 120) return;
    const id = `cap-${Date.now().toString(36)}`;
    edits.updateProject({
      show_captions: true,
      captions: [...cues, { id, start_ms: start, end_ms: end, text: "", words: [] }].toSorted(
        (a, b) => a.start_ms - b.start_ms,
      ),
    });
    setShowAll(true);
    pendingFocus.current = id;
  };
  return (
    <InspectorGroup
      title="Captions"
      aside={cues.length > 0 ? <InspNum>{cues.length}</InspNum> : undefined}
    >
      <SwitchRow
        label="Show captions"
        hint="Burned-in word-highlighted Geist captions"
        checked={Boolean(project.show_captions)}
        onChange={(v) => edits.updateProject({ show_captions: v })}
      />
      <div className="sfield">
        <span className="sfield-label">Style</span>
        <SegmentedControl<CaptionPreset>
          label="Caption style"
          full
          size="sm"
          value={capStyle.preset}
          onChange={(preset) => edits.updateCaptionStyle({ preset })}
          options={CAPTION_PRESETS}
        />
      </div>
      <div className="sfield">
        <span className="sfield-label">Position</span>
        <SegmentedControl<CaptionPosition>
          label="Caption position"
          full
          size="sm"
          value={capStyle.position}
          onChange={(position) => edits.updateCaptionStyle({ position })}
          options={CAPTION_POSITIONS}
        />
      </div>
      <SliderField
        label="Text size"
        min={0.75}
        max={1.5}
        step={0.05}
        value={capStyle.font_scale}
        onChange={(font_scale) => edits.updateCaptionStyle({ font_scale })}
        format={percent}
      />
      <GenerateCaptionsButton tasks={tasks} hasCaptions={cues.length > 0} />
      {tasks.captionDraft && (
        <CaptionDraftCard draft={tasks.captionDraft} current={cues.length} tasks={tasks} />
      )}
      {visible.length > 0 && (
        <ul className="insp-list">
          {visible.map((cue) => (
            <li key={cue.id} className="flex items-center gap-1">
              <button
                type="button"
                className="shrink-0 text-xs ink-3 mono tnum"
                aria-label={`Go to caption at ${formatTimecode(cue.start_ms)}`}
                onClick={() => player.seekTo(cue.start_ms)}
              >
                {formatTimecode(cue.start_ms)}
              </button>
              <input
                aria-label={`Caption at ${formatTimecode(cue.start_ms)}`}
                value={cue.text}
                placeholder="Type a caption"
                ref={(el) => {
                  if (el && cue.id === pendingFocus.current) {
                    pendingFocus.current = null;
                    el.focus();
                  }
                }}
                onChange={(e) => updateCueText(cue.id, e.target.value)}
                className="h-7 min-w-0 flex-1 rounded-md bg-well px-2 text-xs text-ink-1 inset-ring inset-ring-line outline-none placeholder:text-ink-4 focus-visible:inset-ring-line-strong"
              />
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Remove caption at ${formatTimecode(cue.start_ms)}`}
                onClick={() => removeCue(cue.id)}
              >
                <Trash2 strokeWidth={1.75} />
              </Button>
            </li>
          ))}
        </ul>
      )}
      {(hidden > 0 || (showAll && cues.length > CAPTION_PREVIEW)) && (
        <Button variant="ghost" size="sm" className="w-full" onClick={() => setShowAll(!showAll)}>
          {showAll ? "Show fewer" : `Show all ${cues.length} captions`}
        </Button>
      )}
      <div className="flex gap-1.5">
        <Button variant="secondary" size="sm" className="flex-1" onClick={addCue}>
          <Plus data-icon="inline-start" strokeWidth={1.75} />
          Add at playhead
        </Button>
        {cues.length > 0 && (
          <Button
            variant="ghost"
            size="sm"
            className="flex-1"
            onClick={() => edits.updateProject({ captions: [], show_captions: false })}
          >
            <Trash2 data-icon="inline-start" strokeWidth={1.75} />
            Clear all
          </Button>
        )}
      </div>
      {cues.length > 0 && (
        <div className="flex gap-1.5">
          <Button
            variant="secondary"
            size="sm"
            className="flex-1"
            onClick={() => tasks.exportSubtitles("srt")}
          >
            <Download data-icon="inline-start" strokeWidth={1.75} />
            Export .srt
          </Button>
          <Button
            variant="secondary"
            size="sm"
            className="flex-1"
            onClick={() => tasks.exportSubtitles("vtt")}
          >
            <Download data-icon="inline-start" strokeWidth={1.75} />
            Export .vtt
          </Button>
        </div>
      )}
    </InspectorGroup>
  );
}

function TranscriptGroup({ project, player, edits }: InspectorContext) {
  const { updateProject } = edits;
  const { projectRef, playheadRef, seekTo } = player;
  const onChangeCuts = useCallback(
    (cuts: [number, number][]) => updateProject({ trim: { ...projectRef.current.trim, cuts } }),
    [projectRef, updateProject],
  );
  return (
    <TranscriptPanel
      captions={project.captions ?? []}
      cuts={project.trim.cuts}
      playheadRef={playheadRef}
      onSeek={seekTo}
      onChangeCuts={onChangeCuts}
    />
  );
}

export function AudioTab(ctx: InspectorContext) {
  return (
    <>
      <CleanupGroup {...ctx} />
      <LevelsGroup {...ctx} />
      <MusicGroup {...ctx} />
      <StudioMixGroup {...ctx} />
      <CaptionsGroup {...ctx} />
      <TranscriptGroup {...ctx} />
      <PreviewGroup {...ctx} />
    </>
  );
}
