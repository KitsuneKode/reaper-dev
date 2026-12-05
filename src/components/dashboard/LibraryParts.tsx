import { FolderOpen, PlugZap, Trash2 } from "lucide-react";
import type { ReactNode } from "react";
import { Alert, AlertAction, AlertDescription, AlertTitle } from "@/components/ui/alert";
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
import { useRevealInFiles } from "../../hooks/useRevealInFiles";
import { type FolderTarget, LIBRARY_FOLDERS } from "../../lib/files";
import { cn } from "../../lib/utils";
import { BrandMark } from "../Brand";
import { Hint } from "../hint";
import type { Space, ToastFn } from "./types";

export function IconAction({
  label,
  onClick,
  children,
  danger,
  disabled,
}: {
  label: string;
  onClick: () => void;
  children: ReactNode;
  danger?: boolean;
  disabled?: boolean;
}) {
  return (
    <Hint label={label}>
      <button
        type="button"
        className={cn("card-action pressable", danger && "is-danger")}
        aria-label={label}
        disabled={disabled}
        onClick={onClick}
      >
        {children}
      </button>
    </Hint>
  );
}

export function RevealAction({ path, onToast }: { path: string; onToast: ToastFn }) {
  const { reveal, revealing } = useRevealInFiles((text) => onToast(text, { error: true }));
  return (
    <IconAction label="Reveal in Files" disabled={revealing} onClick={() => void reveal(path)}>
      <FolderOpen strokeWidth={1.75} />
    </IconAction>
  );
}

export function LibraryEmpty({
  title,
  body,
  actions,
  plate = false,
}: {
  title: string;
  body: string;
  actions: ReactNode;
  /** The brand plate behind it, for the empty library (not for a search with no matches). */
  plate?: boolean;
}) {
  const empty = (
    <Empty className="min-h-96">
      <EmptyHeader>
        <EmptyMedia>
          <BrandMark size={40} />
        </EmptyMedia>
        <EmptyTitle>{title}</EmptyTitle>
        <EmptyDescription>{body}</EmptyDescription>
      </EmptyHeader>
      <EmptyContent className="flex-row justify-center">{actions}</EmptyContent>
    </Empty>
  );
  return plate ? <div className="plate rounded-(--r-card)">{empty}</div> : empty;
}

export function EngineOfflineCard({
  checking,
  onRetry,
}: {
  checking: boolean;
  onRetry: () => void;
}) {
  return (
    <Alert role="status" className="mb-5">
      <PlugZap strokeWidth={1.75} />
      <AlertTitle>{checking ? "Checking connection…" : "Engine offline"}</AlertTitle>
      <AlertDescription>
        Recording and export need the Reaper engine. You can edit a sample now.
      </AlertDescription>
      <AlertAction>
        <Button variant="secondary" size="sm" disabled={checking} onClick={onRetry}>
          {checking && <Spinner data-icon="inline-start" />}
          {checking ? "Checking…" : "Check again"}
        </Button>
      </AlertAction>
    </Alert>
  );
}

export function SpaceHeading({
  count,
  total,
  noun,
  hint,
  selected = 0,
  onClearSelection,
  onDeleteSelection,
}: {
  count: number;
  total: number;
  noun: string;
  hint?: string;
  selected?: number;
  onClearSelection?: () => void;
  onDeleteSelection?: () => void;
}) {
  const label =
    count === total ? `${total} ${noun}${total === 1 ? "" : "s"}` : `${count} of ${total} ${noun}s`;
  return (
    <div className="space-heading">
      <span className="tnum">{label}</span>
      {selected > 0 ? (
        <span className="ml-auto flex items-center gap-1" role="status">
          <span className="tnum text-ink-2">{selected} selected</span>
          <Button variant="ghost" size="sm" onClick={onClearSelection}>
            Clear
          </Button>
          <Button variant="destructive" size="sm" onClick={onDeleteSelection}>
            <Trash2 data-icon="inline-start" strokeWidth={1.75} />
            Delete
          </Button>
        </span>
      ) : (
        hint && <span className="space-hint">{hint}</span>
      )}
    </div>
  );
}

export function ReplayStrip({ onSave, onStop }: { onSave: () => void; onStop: () => void }) {
  return (
    <div className="replay-strip" role="status">
      <span className="replay-dot" aria-hidden="true" />
      <span className="flex-1">Replay buffer is recording the last few minutes.</span>
      <Button variant="ghost" size="sm" onClick={onStop}>
        Stop
      </Button>
      <Button variant="secondary" size="sm" onClick={onSave}>
        Save clip
      </Button>
    </div>
  );
}

export function FolderHint({
  space,
  target,
  onToast,
  className = "lib-path",
}: {
  space: Space;
  target: FolderTarget | null;
  onToast: ToastFn;
  className?: string;
}) {
  const folder = LIBRARY_FOLDERS[space];
  const { revealTarget, revealing } = useRevealInFiles((text) => onToast(text, { error: true }));
  if (!target) {
    return (
      <Hint label={folder.title}>
        <span className={cn(className, "mono")}>{folder.path}</span>
      </Hint>
    );
  }
  return (
    <Hint label={`Reveal in Files · ${folder.title}`}>
      <button
        type="button"
        className={cn(className, "is-button mono pressable")}
        aria-label={`Reveal ${folder.path} in Files`}
        disabled={revealing}
        onClick={() => void revealTarget(target)}
      >
        <FolderOpen strokeWidth={1.75} aria-hidden="true" />
        {folder.path}
      </button>
    </Hint>
  );
}
