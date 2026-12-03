import { AudioLines, Scissors, Search, Undo2 } from "lucide-react";
import {
  type KeyboardEvent,
  type MouseEvent,
  memo,
  useCallback,
  useDeferredValue,
  useMemo,
  useRef,
  useState,
} from "react";
import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "@/components/ui/empty";
import { Spinner } from "@/components/ui/spinner";
import { cn } from "@/lib/utils";
import { formatTimecode } from "../../../lib/spring";
import type { CaptionCue } from "../../../lib/types";
import {
  cutAllFillers,
  detectTranscriptPauses,
  findActiveWordId,
  findMatchingWordIds,
  flattenTranscriptWords,
  formatPauseLength,
  formatSavedTime,
  groupWordsByCue,
  pausesByPrecedingWord,
  tightenAllPauses,
  togglePauseCut,
  toggleWordCut,
  totalCutMs,
  type TranscriptCueGroup,
  type TranscriptPauseGap,
  type TranscriptWordToken,
  uncutFillerMs,
  uncutPauseMs,
} from "../transcriptEdits";
import { InspNum } from "./InspectorGroup";

export interface TranscriptPanelProps {
  captions: CaptionCue[];
  cuts: [number, number][];
  playheadMs: number;
  onSeek: (ms: number) => void;
  onChangeCuts: (nextCuts: [number, number][]) => void;
  onTranscribe?: () => void;
  transcribing?: boolean;
}

type WordIntent = "select" | "toggle" | "prev" | "next";

const NO_MATCHES: ReadonlySet<string> = new Set();

const WORD_KEYS: Partial<Record<string, WordIntent>> = {
  Delete: "toggle",
  Backspace: "toggle",
  ArrowLeft: "prev",
  ArrowRight: "next",
};

function TranscriptEmpty({
  onTranscribe,
  transcribing,
}: Pick<TranscriptPanelProps, "onTranscribe" | "transcribing">) {
  return (
    <Empty>
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <AudioLines strokeWidth={1.75} />
        </EmptyMedia>
        <EmptyTitle>No transcript yet</EmptyTitle>
        <EmptyDescription>
          Transcribe the voice track, then cut words, fillers and pauses straight from the text.
        </EmptyDescription>
      </EmptyHeader>
      {onTranscribe && (
        <EmptyContent>
          <Button size="sm" disabled={transcribing} onClick={onTranscribe}>
            {transcribing ? (
              <Spinner data-icon="inline-start" />
            ) : (
              <AudioLines data-icon="inline-start" strokeWidth={1.75} />
            )}
            {transcribing ? "Transcribing…" : "Transcribe audio"}
          </Button>
        </EmptyContent>
      )}
    </Empty>
  );
}

function BulkAction({
  count,
  noun,
  verb,
  savedMs,
  onApply,
}: {
  count: number;
  noun: string;
  verb: string;
  savedMs: number;
  onApply: () => void;
}) {
  if (count === 0) return null;
  return (
    <Button variant="secondary" size="xs" onClick={onApply}>
      <Scissors data-icon="inline-start" strokeWidth={1.75} />
      {verb} {count} {count === 1 ? noun : `${noun}s`}
      <span className="mono text-ink-3">{formatSavedTime(savedMs)}</span>
    </Button>
  );
}

function SearchField({
  query,
  matchCount,
  onQuery,
  onNext,
}: {
  query: string;
  matchCount: number;
  onQuery: (q: string) => void;
  onNext: () => void;
}) {
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Enter") onNext();
    if (e.key === "Escape" && query) {
      e.stopPropagation();
      onQuery("");
    }
  };
  return (
    <div className="relative flex items-center">
      <Search
        className="pointer-events-none absolute left-2 size-3.5 text-ink-4"
        strokeWidth={2}
        aria-hidden="true"
      />
      <input
        aria-label="Find in transcript"
        value={query}
        onChange={(e) => onQuery(e.target.value)}
        onKeyDown={onKeyDown}
        placeholder="Find a word"
        spellCheck={false}
        autoComplete="off"
        className="h-7 min-w-0 flex-1 rounded-md bg-well pr-16 pl-7 text-xs text-ink-1 inset-ring inset-ring-line outline-none placeholder:text-ink-4 focus-visible:inset-ring-line-strong focus-visible:ring-3 focus-visible:ring-ring/50"
      />
      {query && (
        <span
          className="pointer-events-none absolute right-2 text-2xs text-ink-3 tnum"
          aria-live="polite"
        >
          {matchCount === 0 ? "No match" : `${matchCount} found`}
        </span>
      )}
    </div>
  );
}

const WordChip = memo(function WordChip({
  word,
  active,
  matched,
  selected,
  focusable,
  onWord,
}: {
  word: TranscriptWordToken;
  active: boolean;
  matched: boolean;
  selected: boolean;
  focusable: boolean;
  onWord: (word: TranscriptWordToken, intent: WordIntent) => void;
}) {
  const onClick = (e: MouseEvent<HTMLButtonElement>) =>
    onWord(word, e.shiftKey ? "toggle" : "select");
  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    const intent = WORD_KEYS[e.key];
    if (!intent) return;
    e.preventDefault();
    onWord(word, intent);
  };
  return (
    <button
      type="button"
      data-word-id={word.id}
      tabIndex={focusable ? 0 : -1}
      aria-label={word.isCut ? `${word.word} (cut)` : undefined}
      onClick={onClick}
      onDoubleClick={() => onWord(word, "toggle")}
      onKeyDown={onKeyDown}
      className={cn(
        "rounded-sm px-0.5 text-ink-1 transition-colors duration-150 ease-out outline-none select-none hover:bg-well-hover focus-visible:ring-2 focus-visible:ring-ring/50 motion-reduce:transition-none",
        word.isFiller &&
          "text-ink-3 underline decoration-ink-4 decoration-dotted underline-offset-4",
        word.isCut && "text-ink-4 no-underline line-through decoration-ink-4 hover:text-ink-3",
        matched && "bg-primary-soft",
        selected && "inset-ring inset-ring-primary-line",
        active && "bg-primary-fill text-primary-foreground hover:bg-primary-fill-hover",
      )}
    >
      {word.word}
    </button>
  );
});

function PauseChip({
  pause,
  onToggle,
}: {
  pause: TranscriptPauseGap;
  onToggle: (pause: TranscriptPauseGap) => void;
}) {
  const length = formatPauseLength(pause.durationMs);
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-label={pause.isCut ? `Restore ${length} pause` : `Cut ${length} pause`}
      onClick={() => onToggle(pause)}
      className={cn(
        "mx-0.5 rounded-sm px-1 text-2xs text-ink-3 mono transition-colors duration-150 ease-out hover:bg-well-hover hover:text-ink-1 motion-reduce:transition-none",
        pause.isCut && "text-ink-4 line-through",
      )}
    >
      · {length} ·
    </button>
  );
}

const CueLine = memo(function CueLine({
  group,
  activeId,
  selectedId,
  focusId,
  matches,
  pauses,
  onWord,
  onPause,
  onSeek,
}: {
  group: TranscriptCueGroup;
  activeId: string | null;
  selectedId: string | null;
  focusId: string | null;
  matches: ReadonlySet<string>;
  pauses: ReadonlyMap<string, TranscriptPauseGap>;
  onWord: (word: TranscriptWordToken, intent: WordIntent) => void;
  onPause: (pause: TranscriptPauseGap) => void;
  onSeek: (ms: number) => void;
}) {
  return (
    <p className="text-sm text-ink-2">
      <button
        type="button"
        tabIndex={-1}
        aria-label={`Go to ${formatTimecode(group.startMs)}`}
        onClick={() => onSeek(group.startMs)}
        className="mr-1 text-2xs text-ink-4 mono hover:text-ink-2"
      >
        {formatTimecode(group.startMs)}
      </button>
      {group.words.map((word) => {
        const pause = pauses.get(word.id);
        return (
          <span key={word.id}>
            <WordChip
              word={word}
              active={word.id === activeId}
              matched={matches.has(word.id)}
              selected={word.id === selectedId}
              focusable={word.id === focusId}
              onWord={onWord}
            />
            {pause ? <PauseChip pause={pause} onToggle={onPause} /> : " "}
          </span>
        );
      })}
    </p>
  );
});

function SelectionBar({
  word,
  onToggle,
}: {
  word: TranscriptWordToken;
  onToggle: (word: TranscriptWordToken) => void;
}) {
  return (
    <div className="flex items-center justify-between gap-2 rounded-md bg-well py-1 pr-1 pl-2.5 inset-ring inset-ring-line">
      <span className="flex min-w-0 items-baseline gap-2 text-xs">
        <span className={cn("truncate text-ink-1", word.isCut && "text-ink-3 line-through")}>
          “{word.word}”
        </span>
        <span className="text-2xs text-ink-3 mono">{formatTimecode(word.startMs)}</span>
      </span>
      <Button variant="ghost" size="xs" onClick={() => onToggle(word)}>
        {word.isCut ? (
          <Undo2 data-icon="inline-start" strokeWidth={1.75} />
        ) : (
          <Scissors data-icon="inline-start" strokeWidth={1.75} />
        )}
        {word.isCut ? "Restore" : "Cut word"}
      </Button>
    </div>
  );
}

function useTranscriptModel(captions: CaptionCue[], cuts: [number, number][], query: string) {
  const words = useMemo(() => flattenTranscriptWords(captions, cuts), [captions, cuts]);
  const pauses = useMemo(() => detectTranscriptPauses(words, cuts), [words, cuts]);
  const pauseMap = useMemo(() => pausesByPrecedingWord(words, pauses), [words, pauses]);
  const groups = useMemo(() => groupWordsByCue(words), [words]);
  const matches = useMemo(
    () => (query.trim() ? findMatchingWordIds(words, query) : NO_MATCHES),
    [words, query],
  );
  const indexById = useMemo(() => new Map(words.map((w, i) => [w.id, i])), [words]);
  return { words, pauses, pauseMap, groups, matches, indexById };
}

function idInCue(cueId: string, word: TranscriptWordToken | null | undefined) {
  return word && word.cueId === cueId ? word.id : null;
}

function TranscriptEditor({
  captions,
  cuts,
  playheadMs,
  onSeek,
  onChangeCuts,
}: TranscriptPanelProps) {
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const deferredQuery = useDeferredValue(query);
  const { words, pauses, pauseMap, groups, matches, indexById } = useTranscriptModel(
    captions,
    cuts,
    deferredQuery,
  );
  const activeId = findActiveWordId(words, playheadMs);
  const selectedIdx = selectedId === null ? undefined : indexById.get(selectedId);
  const selected = selectedIdx === undefined ? null : words[selectedIdx];
  const focusWord = selected ?? words[0] ?? null;
  const activeWord = activeId === null ? null : words[indexById.get(activeId) ?? -1];
  const fillers = words.filter((w) => w.isFiller && !w.isCut);
  const openPauses = pauses.filter((p) => !p.isCut);
  const visibleGroups =
    matches.size > 0 ? groups.filter((g) => g.words.some((w) => matches.has(w.id))) : groups;

  const toggleWord = useCallback(
    (word: TranscriptWordToken) => onChangeCuts(toggleWordCut(cuts, word)),
    [cuts, onChangeCuts],
  );
  const togglePause = useCallback(
    (pause: TranscriptPauseGap) => onChangeCuts(togglePauseCut(cuts, pause)),
    [cuts, onChangeCuts],
  );
  const onWord = useCallback(
    (word: TranscriptWordToken, intent: WordIntent) => {
      if (intent === "toggle") return toggleWord(word);
      const at = indexById.get(word.id) ?? 0;
      const target = intent === "select" ? word : words[at + (intent === "next" ? 1 : -1)];
      if (!target) return;
      setSelectedId(target.id);
      onSeek(target.startMs);
      if (intent !== "select") {
        bodyRef.current
          ?.querySelector<HTMLButtonElement>(`[data-word-id="${CSS.escape(target.id)}"]`)
          ?.focus();
      }
    },
    [indexById, words, onSeek, toggleWord],
  );
  const seekNextMatch = () => {
    const next = words.find((w) => matches.has(w.id) && w.startMs > playheadMs + 1);
    const first = words.find((w) => matches.has(w.id));
    const target = next ?? first;
    if (target) onWord(target, "select");
  };

  return (
    <div className="flex flex-col gap-2.5">
      <SearchField
        query={query}
        matchCount={matches.size}
        onQuery={setQuery}
        onNext={seekNextMatch}
      />
      {(fillers.length > 0 || openPauses.length > 0) && (
        <div className="flex flex-wrap gap-1.5">
          <BulkAction
            count={fillers.length}
            noun="filler"
            verb="Cut"
            savedMs={uncutFillerMs(words)}
            onApply={() => onChangeCuts(cutAllFillers(words, cuts))}
          />
          <BulkAction
            count={openPauses.length}
            noun="pause"
            verb="Tighten"
            savedMs={uncutPauseMs(pauses)}
            onApply={() => onChangeCuts(tightenAllPauses(pauses, cuts))}
          />
        </div>
      )}
      <div className="flex items-baseline justify-between gap-2">
        <p className="insp-note">Click to jump. Double-click or ⌫ to cut.</p>
        {cuts.length > 0 && <InspNum strong>{formatSavedTime(totalCutMs(cuts))}</InspNum>}
      </div>
      <div
        ref={bodyRef}
        className="flex max-h-96 flex-col gap-2 overflow-y-auto rounded-md bg-well p-2.5 inset-ring inset-ring-line"
      >
        {visibleGroups.map((group) => (
          <CueLine
            key={group.cueId}
            group={group}
            activeId={idInCue(group.cueId, activeWord)}
            selectedId={idInCue(group.cueId, selected)}
            focusId={idInCue(group.cueId, focusWord)}
            matches={matches}
            pauses={pauseMap}
            onWord={onWord}
            onPause={togglePause}
            onSeek={onSeek}
          />
        ))}
      </div>
      {selected && <SelectionBar word={selected} onToggle={toggleWord} />}
    </div>
  );
}

export function TranscriptPanel(props: TranscriptPanelProps) {
  if (props.captions.length === 0) {
    return <TranscriptEmpty onTranscribe={props.onTranscribe} transcribing={props.transcribing} />;
  }
  return <TranscriptEditor {...props} />;
}
