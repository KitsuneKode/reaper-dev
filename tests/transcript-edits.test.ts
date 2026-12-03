import { describe, expect, test } from "bun:test";
import {
  addCutRange,
  cutAllFillers,
  cutCoverage,
  detectTranscriptPauses,
  findActiveWordId,
  findMatchingWordIds,
  flattenTranscriptWords,
  formatSavedTime,
  groupWordsByCue,
  isFillerWord,
  mergeCutRanges,
  pausesByPrecedingWord,
  removeCutRange,
  tightenAllPauses,
  toggleWordCut,
  totalCutMs,
  uncutFillerMs,
  uncutPauseMs,
} from "../src/editor/video/transcriptEdits";
import type { CaptionCue } from "../src/lib/types";

const timedCue: CaptionCue = {
  id: "c1",
  start_ms: 0,
  end_ms: 2400,
  text: "So um this is, like, great",
  words: [
    { word: "So", start_ms: 0, end_ms: 200 },
    { word: "um", start_ms: 250, end_ms: 450 },
    { word: "this", start_ms: 1400, end_ms: 1600 },
    { word: "is,", start_ms: 1600, end_ms: 1800 },
    { word: "like,", start_ms: 1800, end_ms: 2000 },
    { word: "great", start_ms: 2000, end_ms: 2400 },
  ],
};

const untimedCue: CaptionCue = {
  id: "c2",
  start_ms: 3200,
  end_ms: 4000,
  text: "  hello   there world  now ",
};

describe("isFillerWord", () => {
  test("matches hesitations case-insensitively and ignores punctuation", () => {
    for (const w of [
      "um",
      "Uh,",
      "UHH...",
      "umm",
      "erm",
      "er",
      "Hmm?",
      "“like”",
      "Basically",
      "actually!",
      "literally",
    ]) {
      expect(isFillerWord(w)).toBe(true);
    }
  });

  test("matches elongated hesitations and phrases", () => {
    expect(isFillerWord("ummmm")).toBe(true);
    expect(isFillerWord("uhhhh")).toBe(true);
    expect(isFillerWord("You know,")).toBe(true);
  });

  test("leaves real words alone", () => {
    for (const w of ["", "...", "umbrella", "her", "under", "great", "know", "likely"]) {
      expect(isFillerWord(w)).toBe(false);
    }
  });
});

describe("mergeCutRanges", () => {
  test("sorts, merges overlaps and near-adjacent ranges", () => {
    expect(
      mergeCutRanges([
        [500, 700],
        [100, 200],
        [150, 300],
        [330, 400],
      ]),
    ).toEqual([
      [100, 400],
      [500, 700],
    ]);
  });

  test("keeps ranges further apart than the tolerance separate", () => {
    expect(
      mergeCutRanges([
        [0, 100],
        [141, 200],
      ]),
    ).toEqual([
      [0, 100],
      [141, 200],
    ]);
  });

  test("drops zero, inverted and non-finite ranges", () => {
    expect(
      mergeCutRanges([
        [10, 10],
        [20, 5],
        [Number.NaN, 30],
        [0, Infinity],
        [40, 60],
      ]),
    ).toEqual([[40, 60]]);
  });

  test("does not mutate its input", () => {
    const cuts: [number, number][] = [
      [0, 100],
      [50, 200],
    ];
    mergeCutRanges(cuts);
    expect(cuts).toEqual([
      [0, 100],
      [50, 200],
    ]);
  });
});

describe("addCutRange / removeCutRange", () => {
  test("adds and merges", () => {
    expect(addCutRange([[0, 100]], [90, 300])).toEqual([[0, 300]]);
  });

  test("removes from the middle of a cut, splitting it", () => {
    expect(removeCutRange([[0, 1000]], [400, 600])).toEqual([
      [0, 400],
      [600, 1000],
    ]);
  });

  test("trims overlapping edges and removes covered cuts", () => {
    expect(
      removeCutRange(
        [
          [0, 300],
          [500, 700],
          [900, 1200],
        ],
        [200, 1000],
      ),
    ).toEqual([
      [0, 200],
      [1000, 1200],
    ]);
  });

  test("drops slivers left behind", () => {
    expect(removeCutRange([[0, 410]], [10, 400])).toEqual([]);
  });

  test("ignores an invalid range", () => {
    expect(removeCutRange([[0, 100]], [50, 50])).toEqual([[0, 100]]);
  });
});

describe("flattenTranscriptWords", () => {
  test("uses word timestamps and flags fillers", () => {
    const words = flattenTranscriptWords([timedCue], []);
    expect(words.map((w) => w.word)).toEqual(["So", "um", "this", "is,", "like,", "great"]);
    expect(words.filter((w) => w.isFiller).map((w) => w.word)).toEqual(["um", "like,"]);
    expect(words[1]).toMatchObject({ id: "c1:1", cueId: "c1", startMs: 250, endMs: 450 });
  });

  test("subdivides cue text evenly when words are missing", () => {
    const words = flattenTranscriptWords([untimedCue], []);
    expect(words.map((w) => [w.word, w.startMs, w.endMs])).toEqual([
      ["hello", 3200, 3400],
      ["there", 3400, 3600],
      ["world", 3600, 3800],
      ["now", 3800, 4000],
    ]);
  });

  test("falls back to text when words is an empty array", () => {
    const words = flattenTranscriptWords([{ ...untimedCue, words: [] }], []);
    expect(words).toHaveLength(4);
  });

  test("orders cues by time and marks cut words", () => {
    const words = flattenTranscriptWords([untimedCue, timedCue], [[250, 450]]);
    expect(words[0]?.cueId).toBe("c1");
    expect(words.find((w) => w.word === "um")?.isCut).toBe(true);
    expect(words.find((w) => w.word === "So")?.isCut).toBe(false);
  });

  test("a word counts as cut only when mostly covered", () => {
    const words = flattenTranscriptWords([timedCue], [[0, 90]]);
    expect(words[0]?.isCut).toBe(false);
    const more = flattenTranscriptWords([timedCue], [[0, 110]]);
    expect(more[0]?.isCut).toBe(true);
  });
});

describe("detectTranscriptPauses", () => {
  const words = flattenTranscriptWords([timedCue, untimedCue], []);

  test("finds long gaps and pads them", () => {
    const pauses = detectTranscriptPauses(words, []);
    expect(pauses).toEqual([
      { startMs: 590, endMs: 1260, durationMs: 670, isCut: false },
      { startMs: 2540, endMs: 3060, durationMs: 520, isCut: false },
    ]);
  });

  test("respects minGap and pad arguments", () => {
    expect(detectTranscriptPauses(words, [], 1000)).toHaveLength(0);
    expect(detectTranscriptPauses(words, [], 700, 0)[0]).toMatchObject({
      startMs: 450,
      endMs: 1400,
    });
    expect(detectTranscriptPauses(words, [], 700, 500)).toHaveLength(0);
  });

  test("marks pauses already cut", () => {
    const pauses = detectTranscriptPauses(words, [[590, 1260]]);
    expect(pauses[0]?.isCut).toBe(true);
    expect(pauses[1]?.isCut).toBe(false);
  });

  test("maps each pause to the word before it", () => {
    const pauses = detectTranscriptPauses(words, []);
    const map = pausesByPrecedingWord(words, pauses);
    expect([...map.keys()]).toEqual(["c1:1", "c1:5"]);
  });
});

describe("toggleWordCut", () => {
  test("cuts and then restores one word", () => {
    const [, um] = flattenTranscriptWords([timedCue], []);
    if (!um) throw new Error("missing word");
    const cut = toggleWordCut([], um);
    expect(cut).toEqual([[250, 450]]);
    const [, again] = flattenTranscriptWords([timedCue], cut);
    if (!again) throw new Error("missing word");
    expect(again.isCut).toBe(true);
    expect(toggleWordCut(cut, again)).toEqual([]);
  });

  test("restores one word out of a merged run", () => {
    const words = flattenTranscriptWords([timedCue], [[1400, 2400]]);
    const is = words.find((w) => w.word === "is,");
    if (!is) throw new Error("missing word");
    expect(is.isCut).toBe(true);
    expect(toggleWordCut([[1400, 2400]], is)).toEqual([
      [1400, 1600],
      [1800, 2400],
    ]);
  });
});

describe("bulk edits", () => {
  const words = flattenTranscriptWords([timedCue], []);

  test("cutAllFillers cuts every uncut filler and keeps existing cuts", () => {
    expect(cutAllFillers(words, [[3000, 3500]])).toEqual([
      [250, 450],
      [1800, 2000],
      [3000, 3500],
    ]);
    expect(uncutFillerMs(words)).toBe(400);
  });

  test("cutAllFillers is idempotent", () => {
    const once = cutAllFillers(words, []);
    const twice = cutAllFillers(flattenTranscriptWords([timedCue], once), once);
    expect(twice).toEqual(once);
  });

  test("tightenAllPauses cuts only open pauses", () => {
    const all = flattenTranscriptWords([timedCue, untimedCue], []);
    const pauses = detectTranscriptPauses(all, [[590, 1260]]);
    expect(uncutPauseMs(pauses)).toBe(520);
    expect(tightenAllPauses(pauses, [[590, 1260]])).toEqual([
      [590, 1260],
      [2540, 3060],
    ]);
  });
});

describe("helpers", () => {
  const words = flattenTranscriptWords([timedCue, untimedCue], []);

  test("findActiveWordId finds the word under the playhead", () => {
    expect(findActiveWordId(words, 300)).toBe("c1:1");
    expect(findActiveWordId(words, 1600)).toBe("c1:3");
    expect(findActiveWordId(words, 800)).toBeNull();
    expect(findActiveWordId([], 0)).toBeNull();
  });

  test("findMatchingWordIds matches phrases with a prefix on the last term", () => {
    expect([...findMatchingWordIds(words, "this is")]).toEqual(["c1:2", "c1:3"]);
    expect([...findMatchingWordIds(words, "gre")]).toEqual(["c1:5"]);
    expect([...findMatchingWordIds(words, "  ")]).toEqual([]);
  });

  test("groupWordsByCue keeps cue order", () => {
    const groups = groupWordsByCue(words);
    expect(groups.map((g) => [g.cueId, g.words.length, g.startMs])).toEqual([
      ["c1", 6, 0],
      ["c2", 4, 3200],
    ]);
  });

  test("cut totals and formatting", () => {
    expect(
      totalCutMs([
        [0, 1000],
        [500, 1500],
        [3000, 3200],
      ]),
    ).toBe(1700);
    expect(cutCoverage([[0, 50]], 0, 100)).toBe(0.5);
    expect(formatSavedTime(3240)).toBe("−3.2s");
  });
});
