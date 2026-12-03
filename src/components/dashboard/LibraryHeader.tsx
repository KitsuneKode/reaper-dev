import { Moon, Search, Settings2, Sun, X } from "lucide-react";
import { Separator } from "@/components/ui/separator";
import type { RefObject } from "react";
import { folderRevealTarget } from "../../lib/files";
import { BrandMark } from "../Brand";
import { Button } from "@/components/ui/button";
import { Kbd } from "@/components/ui/kbd";
import { SegmentedControl } from "../fields";
import { Hint } from "../hint";
import { CaptureControls } from "./CaptureControls";
import { FolderHint } from "./LibraryParts";
import type { DashboardProps, Space } from "./types";

interface LibraryHeaderProps extends DashboardProps {
  space: Space;
  onSpaceChange: (space: Space) => void;
  counts: Record<Space, number>;
  query: string;
  onQueryChange: (q: string) => void;
  searchRef: RefObject<HTMLInputElement | null>;
  onOpenSettings: () => void;
}

function EngineDot({ connected }: { connected: boolean }) {
  return (
    <Hint label={connected ? "Engine ready" : "Engine is starting"}>
      <span className="lib-engine" data-ok={connected ? "true" : "false"}>
        <span className="sr-only">{connected ? "Engine ready" : "Engine is starting"}</span>
      </span>
    </Hint>
  );
}

function SpaceLabel({ label, count }: { label: string; count: number }) {
  return (
    <>
      {label}
      <span className="lib-count tnum">{count}</span>
    </>
  );
}

function LibrarySearch({
  space,
  query,
  onQueryChange,
  searchRef,
}: Pick<LibraryHeaderProps, "space" | "query" | "onQueryChange" | "searchRef">) {
  const srLabel =
    space === "video"
      ? "Search recordings"
      : space === "exports"
        ? "Search exported files"
        : "Search screenshots and their text";
  const placeholder =
    space === "video"
      ? "Search recordings"
      : space === "exports"
        ? "Search exports"
        : "Search titles and text";
  return (
    <label className="lib-search">
      <Search strokeWidth={1.75} aria-hidden="true" />
      <span className="sr-only">{srLabel}</span>
      <input
        ref={searchRef}
        value={query}
        onChange={(e) => onQueryChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key !== "Escape") return;
          onQueryChange("");
          e.currentTarget.blur();
        }}
        placeholder={placeholder}
        spellCheck={false}
        autoComplete="off"
      />
      {query ? (
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label="Clear search"
          onClick={() => {
            onQueryChange("");
            searchRef.current?.focus();
          }}
        >
          <X strokeWidth={2} />
        </Button>
      ) : (
        <Kbd aria-hidden="true">/</Kbd>
      )}
    </label>
  );
}

export function LibraryHeader(props: LibraryHeaderProps) {
  const { space, counts, theme, onThemeChange, capabilities } = props;
  const dark = theme === "dark";
  const target = capabilities.bridge_connected
    ? folderRevealTarget(space, props.projects, props.lastExportPath)
    : null;
  return (
    <header className="lib-header">
      <div className="lib-brand">
        <BrandMark size={24} />
        <span className="lib-word">Reaper</span>
        <EngineDot connected={capabilities.bridge_connected} />
      </div>

      <nav className="lib-spaces" aria-label="Library">
        <SegmentedControl<Space>
          label="Library space"
          value={space}
          onChange={props.onSpaceChange}
          options={[
            { value: "video", label: <SpaceLabel label="Recordings" count={counts.video} /> },
            {
              value: "screenshot",
              label: <SpaceLabel label="Screenshots" count={counts.screenshot} />,
            },
            { value: "exports", label: <SpaceLabel label="Exports" count={counts.exports} /> },
          ]}
        />
        <FolderHint space={space} target={target} onToast={props.onToast} />
      </nav>

      <div className="lib-actions">
        <LibrarySearch {...props} />
        <Hint label={dark ? "Light appearance" : "Dark appearance"}>
          <Button
            variant="ghost"
            size="icon"
            className="lib-hide-sm"
            aria-label={dark ? "Use light appearance" : "Use dark appearance"}
            onClick={() => onThemeChange(dark ? "light" : "dark")}
          >
            {dark ? <Sun strokeWidth={1.75} /> : <Moon strokeWidth={1.75} />}
          </Button>
        </Hint>
        <Hint label="Settings">
          <Button
            variant="ghost"
            size="icon"
            aria-label="Settings"
            aria-haspopup="dialog"
            onClick={props.onOpenSettings}
          >
            <Settings2 strokeWidth={1.75} />
          </Button>
        </Hint>
        <Separator orientation="vertical" className="lib-sep" />
        <CaptureControls {...props} />
      </div>
    </header>
  );
}
