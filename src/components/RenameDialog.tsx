import { type FormEvent, useId, useState } from "react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";

export const TITLE_MAX = 120;

/** The title to save, or null when the field is empty or unchanged. */
export function renamedTitle(value: string, current: string): string | null {
  const next = value.replaceAll(/\s+/g, " ").trim().slice(0, TITLE_MAX);
  return next && next !== current ? next : null;
}

interface RenameDialogProps {
  /** The project being renamed; null keeps the dialog closed. */
  target: { id: string; title: string } | null;
  onRename: (id: string, title: string) => void;
  onClose: () => void;
  /** Where focus goes when the dialog closes (the card or row it was opened from). */
  returnFocus: () => HTMLElement | null;
}

function RenameForm({
  target,
  onRename,
  onClose,
}: Omit<RenameDialogProps, "target" | "returnFocus"> & { target: { id: string; title: string } }) {
  const [value, setValue] = useState(target.title);
  const inputId = useId();
  const next = renamedTitle(value, target.title);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (next) onRename(target.id, next);
    onClose();
  };
  return (
    <form className="contents" onSubmit={submit}>
      <DialogHeader>
        <DialogTitle>Rename</DialogTitle>
        <DialogDescription>
          The file on disk keeps its name; this is the title in Reaper.
        </DialogDescription>
      </DialogHeader>
      <label htmlFor={inputId} className="sr-only">
        Title
      </label>
      <Input
        id={inputId}
        value={value}
        maxLength={TITLE_MAX}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => setValue(e.target.value)}
        onFocus={(e) => e.currentTarget.select()}
      />
      <DialogFooter>
        <Button type="button" variant="secondary" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" disabled={next === null}>
          Rename
        </Button>
      </DialogFooter>
    </form>
  );
}

export function RenameDialog({ target, onRename, onClose, returnFocus }: RenameDialogProps) {
  return (
    <Dialog open={target !== null} onOpenChange={(open) => !open && onClose()}>
      <DialogContent
        showCloseButton={false}
        finalFocus={() => returnFocus() ?? true}
        data-testid="rename-dialog"
      >
        {target && (
          <RenameForm key={target.id} target={target} onRename={onRename} onClose={onClose} />
        )}
      </DialogContent>
    </Dialog>
  );
}
