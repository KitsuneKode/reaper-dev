import { describe, expect, mock, test } from "bun:test";
import { renamedTitle, TITLE_MAX } from "../src/lib/projectCopy";
import { type LibraryCommands, libraryMenu } from "../src/components/dashboard/libraryMenu";
import { copySlot, duplicateIn, patchById, withoutId } from "../src/editor/video/rangeEdits";
import { stageMenu } from "../src/editor/video/stageMenu";
import {
  type TimelineMenuActions,
  type TimelineMenuState,
  timelineMenu,
} from "../src/editor/video/timelineMenu";
import { arrangeMenu, hasActions, type MenuAction, type MenuSpec } from "../src/lib/menuModel";
import { copyTitle, duplicateOf, newProjectId } from "../src/lib/projectCopy";
import { createDemoScreenshotProject, createDemoVideoProject } from "../src/lib/presets";
import { NO_SELECTION, pick, pickAll, prune, targetsOf } from "../src/lib/selection";
import type { ReaperProject, VideoProject } from "../src/lib/types";

const row = (id: string, extra: Partial<MenuAction> = {}): MenuAction => ({
  id,
  label: id,
  ...extra,
});

function rows(spec: MenuSpec | null): string[] {
  return spec ? arrangeMenu(spec.items).flatMap((s) => s.items.map((i) => i.id)) : [];
}

function find(spec: MenuSpec | null, id: string): MenuAction | undefined {
  return spec?.items.find((i) => i.id === id);
}

describe("menu layout", () => {
  test("groups rows in first-seen order and drops hidden ones", () => {
    const sections = arrangeMenu([
      row("a", { group: "x" }),
      row("b", { group: "y" }),
      row("c", { group: "x" }),
      row("d", { group: "y", hidden: true }),
    ]);
    expect(sections.map((s) => [s.key, s.items.map((i) => i.id)])).toEqual([
      ["x", ["a", "c"]],
      ["y", ["b"]],
    ]);
  });

  test("destructive rows always come last, together", () => {
    const sections = arrangeMenu([
      row("delete", { destructive: true }),
      row("open", { group: "a" }),
      row("remove", { group: "a", destructive: true }),
    ]);
    expect(sections.at(-1)).toMatchObject({ key: "danger" });
    expect(sections.at(-1)?.items.map((i) => i.id)).toEqual(["delete", "remove"]);
  });

  test("a menu with nothing to show doesn't open", () => {
    expect(hasActions(null)).toBe(false);
    expect(hasActions({ items: [row("a", { hidden: true })] })).toBe(false);
    expect(hasActions({ items: [row("a")] })).toBe(true);
  });
});

describe("list selection", () => {
  const order = ["a", "b", "c", "d", "e"];
  const plain = { toggle: false, range: false };
  const ctrl = { toggle: true, range: false };
  const shift = { toggle: false, range: true };
  const ctrlShift = { toggle: true, range: true };

  test("a plain click picks one; Ctrl toggles; Shift picks the run from the anchor", () => {
    let sel = pick(NO_SELECTION, "b", order, plain);
    expect([...sel.ids]).toEqual(["b"]);
    sel = pick(sel, "d", order, ctrl);
    expect([...sel.ids].toSorted()).toEqual(["b", "d"]);
    expect(sel.anchor).toBe("d");
    sel = pick(sel, "a", order, shift);
    expect([...sel.ids].toSorted()).toEqual(["a", "b", "c", "d"]);
    expect(sel.anchor).toBe("d");
    sel = pick(sel, "b", order, ctrl);
    expect(sel.ids.has("b")).toBe(false);
  });

  test("Ctrl+Shift adds a run to what is already picked", () => {
    let sel = pick(NO_SELECTION, "a", order, plain);
    sel = pick(sel, "d", order, ctrl);
    sel = pick(sel, "e", order, ctrlShift);
    expect([...sel.ids].toSorted()).toEqual(["a", "d", "e"]);
  });

  test("Shift with no anchor picks just the one", () => {
    expect([...pick(NO_SELECTION, "c", order, shift).ids]).toEqual(["c"]);
  });

  test("a command aims at the selection only when its target is in it", () => {
    const sel = pickAll(["a", "c"]);
    expect(targetsOf(sel, "c", order)).toEqual(["a", "c"]);
    expect(targetsOf(sel, "b", order)).toEqual(["b"]);
  });

  test("items that left the list leave the selection", () => {
    const sel = pick(pickAll(order), "c", order, ctrl);
    const pruned = prune(sel, ["a", "b", "d"]);
    expect([...pruned.ids].toSorted()).toEqual(["a", "b", "d"]);
    expect(pruned.anchor).toBeNull();
    const same = pickAll(["a"]);
    expect(prune(same, order)).toBe(same);
  });
});

describe("duplicating a project", () => {
  test("ids are sixteen hex digits", () => {
    expect(newProjectId()).toMatch(/^[0-9a-f]{16}$/);
    expect(newProjectId((b) => b.fill(255))).toBe("ffffffffffffffff");
  });

  test("the copy is named after the original, never twice the same", () => {
    expect(copyTitle("Demo", new Set())).toBe("Demo copy");
    expect(copyTitle("Demo", new Set(["Demo copy"]))).toBe("Demo copy 2");
    expect(copyTitle("Demo copy", new Set(["Demo copy", "Demo copy 2"]))).toBe("Demo copy 3");
    expect(copyTitle("  ", new Set())).toBe("Untitled copy");
  });

  test("the copy keeps the media and edits, with a new id and no revision", () => {
    const p = { ...createDemoVideoProject(), revision: 7, title: "Talk" };
    const copy = duplicateOf(p, "0123456789abcdef", [p], new Date("2026-12-05T10:00:00Z"));
    expect(copy).toMatchObject({
      id: "0123456789abcdef",
      title: "Talk copy",
      created_at: "2026-12-05T10:00:00.000Z",
      video_path: p.video_path,
    });
    expect(copy.revision).toBeUndefined();
    expect(copy.zooms).toEqual(p.zooms);
    expect(copy.zooms).not.toBe(p.zooms);
    expect(p.revision).toBe(7);
  });
});

const span = (id: string, start: number, end: number) => ({ id, start_ms: start, end_ms: end });

describe("duplicating on the timeline", () => {
  test("the copy goes in the first gap after the original", () => {
    const list = [span("a", 0, 1000), span("b", 1500, 2000)];
    expect(copySlot(list, list[0]!, 0, 10_000)).toEqual({ start_ms: 2000, end_ms: 3000 });
    expect(copySlot([span("a", 0, 1000)], span("a", 0, 1000), 0, 10_000)).toEqual({
      start_ms: 1000,
      end_ms: 2000,
    });
  });

  test("then before it, and nowhere when the lane is full", () => {
    const list = [span("a", 1000, 2000), span("b", 2000, 3000)];
    expect(copySlot(list, list[1]!, 0, 3000)).toEqual({ start_ms: 0, end_ms: 1000 });
    expect(copySlot(list, list[1]!, 1000, 3000)).toBeNull();
  });

  test("the copy keeps its settings and the lane stays in order", () => {
    const list = [
      { ...span("z1", 0, 500), scale: 2 },
      { ...span("z2", 600, 900), scale: 1.5 },
    ];
    const res = duplicateIn(list, "z1", "z3", 0, 5000);
    expect(res?.copy).toEqual({ id: "z3", start_ms: 900, end_ms: 1400, scale: 2 });
    expect(res?.list.map((x) => x.id)).toEqual(["z1", "z2", "z3"]);
    expect(duplicateIn(list, "nope", "z4", 0, 5000)).toBeNull();
  });

  test("delete and patch touch only the one", () => {
    const list = [span("a", 0, 1), span("b", 1, 2)];
    expect(withoutId(list, "a")).toEqual([span("b", 1, 2)]);
    expect(patchById(list, "b", { end_ms: 5 })[1]).toEqual(span("b", 1, 5));
  });
});

function timelineState(over: Partial<VideoProject> = {}): TimelineMenuState {
  const project = createDemoVideoProject();
  return {
    project: {
      ...project,
      ...over,
      trim: { ...project.trim, ...over.trim },
    },
    muted: false,
    voiceMuted: false,
    hasTakes: false,
  };
}

function timelineActions(): TimelineMenuActions {
  const names = [
    "seek",
    "cutAt",
    "trimAt",
    "addZoomAt",
    "addRampAt",
    "addCaptionAt",
    "addMarkAt",
    "toggleMute",
    "toggleVoiceMute",
    "openZoom",
    "selectMark",
    "duplicate",
    "remove",
    "setZoomScale",
    "setRampSpeed",
    "setCameraMode",
    "setMarkStyle",
    "restoreCut",
    "cutSpan",
  ] as const;
  return Object.fromEntries(names.map((n) => [n, mock(() => {})])) as never;
}

const on = (track: string, state: TimelineMenuState) =>
  rows(timelineMenu({ kind: "track", track, atMs: 0 }, state, timelineActions()));

describe("the timeline menu", () => {
  test("a zoom offers settings, a depth to pick, duplicate, and delete last", () => {
    const s = timelineState();
    const zoom = s.project.zooms[0]!;
    const a = timelineActions();
    const menu = timelineMenu({ kind: "zoom", id: zoom.id }, s, a);
    const ids = rows(menu);
    expect(ids).toContain("settings");
    expect(ids).toContain("depth");
    expect(ids.at(-1)).toBe("delete");
    find(menu, "depth")?.choices?.onChoose("2");
    expect(a.setZoomScale).toHaveBeenCalledWith(zoom.id, 2);
    find(menu, "delete")?.onSelect?.();
    expect(a.remove).toHaveBeenCalledWith("zoom", zoom.id);
  });

  test("a span that is gone has no menu", () => {
    expect(timelineMenu({ kind: "zoom", id: "gone" }, timelineState(), timelineActions())).toBe(
      null,
    );
  });

  test("a track acts at the spot that was clicked", () => {
    const a = timelineActions();
    const menu = timelineMenu({ kind: "track", track: "video", atMs: 4200 }, timelineState(), a);
    expect(menu?.title).toMatch(/^At /);
    find(menu, "cut")?.onSelect?.();
    expect(a.cutAt).toHaveBeenCalledWith(4200);
    find(menu, "add-zoom")?.onSelect?.();
    expect(a.addZoomAt).toHaveBeenCalledWith(4200);
  });

  test("the voice-over row shows only on the voice track and only with takes", () => {
    const s = { ...timelineState(), hasTakes: true };
    expect(on("voice", s)).toContain("voice-mute");
    expect(on("video", s)).not.toContain("voice-mute");
    expect(on("voice", timelineState())).not.toContain("voice-mute");
  });

  test("a quiet pause can be cut, a cut restored", () => {
    const a = timelineActions();
    const quiet = timelineMenu({ kind: "quiet", startMs: 1000, endMs: 2500 }, timelineState(), a);
    expect(quiet?.title).toBe("Quiet pause · 1.5 s");
    find(quiet, "ripple")?.onSelect?.();
    expect(a.cutSpan).toHaveBeenCalledWith(1000, 2500);
    const s = timelineState({ trim: { cuts: [[100, 300]] } as never });
    const cut = timelineMenu({ kind: "cut", index: 0 }, s, a);
    find(cut, "restore")?.onSelect?.();
    expect(a.restoreCut).toHaveBeenCalledWith(0);
    expect(timelineMenu({ kind: "cut", index: 5 }, s, a)).toBeNull();
  });
});

const fn = () => {};

describe("the stage menu", () => {
  test("names the frame and offers copy and save", () => {
    const menu = stageMenu({
      playing: true,
      atMs: 61_000,
      togglePlay: fn,
      copyFrame: fn,
      saveFrame: fn,
      toggleFullscreen: fn,
      addZoom: fn,
      addMark: fn,
    });
    expect(menu.title).toMatch(/^Frame at /);
    expect(find(menu, "play")?.label).toBe("Pause");
    expect(rows(menu)).toEqual(["play", "fullscreen", "copy", "save", "zoom", "mark"]);
  });
});

function commands(): LibraryCommands & Record<string, ReturnType<typeof mock>> {
  const names = [
    "open",
    "exportVideo",
    "copy",
    "copyText",
    "reveal",
    "rename",
    "duplicate",
    "remove",
    "clearSelection",
  ];
  const cmd = Object.fromEntries(names.map((n) => [n, mock(() => {})]));
  return { ...cmd, isBusy: () => false } as never;
}

const video = (id: string, title = "Talk"): ReaperProject => ({
  ...createDemoVideoProject(),
  id,
  title,
  demo_mode: false,
});

const shot = (id: string): ReaperProject => ({
  ...createDemoScreenshotProject(),
  id,
  image_path: `/data/${id}.png`,
});

describe("the library menu", () => {
  test("a recording opens, exports, copies, reveals, renames, duplicates, then deletes", () => {
    const p = video("v1");
    const menu = libraryMenu(p, [p], true, commands());
    expect(menu.title).toBe("Talk");
    expect(rows(menu)).toEqual([
      "open",
      "export",
      "copy",
      "reveal",
      "rename",
      "duplicate",
      "delete",
    ]);
    expect(find(menu, "open")?.label).toBe("Open in editor");
    expect(find(menu, "delete")?.destructive).toBe(true);
  });

  test("a screenshot annotates and copies its text instead of exporting", () => {
    const p = shot("s1");
    const ids = rows(libraryMenu(p, [p], true, commands()));
    expect(ids).toContain("copy-text");
    expect(ids).not.toContain("export");
    expect(find(libraryMenu(p, [p], true, commands()), "open")?.label).toBe("Annotate");
  });

  test("a sample can't be exported, copied or duplicated", () => {
    const p = createDemoVideoProject();
    const menu = libraryMenu(p, [p], true, commands());
    for (const id of ["export", "copy", "duplicate"]) expect(find(menu, id)?.disabled).toBe(true);
    expect(find(menu, "rename")?.disabled).toBeFalsy();
  });

  test("a selection acts on all of it with one delete", () => {
    const items = [video("v1"), video("v2"), shot("s1")];
    const cmd = commands();
    const menu = libraryMenu(items[0]!, items, true, cmd);
    expect(menu.title).toBe("3 items selected");
    expect(find(menu, "export-all")?.label).toBe("Export 2 recordings");
    find(menu, "delete")?.onSelect?.();
    expect(cmd.remove).toHaveBeenCalledWith(["v1", "v2", "s1"]);
    expect(rows(menu).at(-1)).toBe("delete");
  });
});

describe("renaming", () => {
  test("tidies the title and refuses an empty or unchanged one", () => {
    expect(renamedTitle("  Product   demo \n", "Old")).toBe("Product demo");
    expect(renamedTitle("   ", "Old")).toBeNull();
    expect(renamedTitle(" Old ", "Old")).toBeNull();
    expect(renamedTitle("x".repeat(500), "Old")?.length).toBe(TITLE_MAX);
  });
});
