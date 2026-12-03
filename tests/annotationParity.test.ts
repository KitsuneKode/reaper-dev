import { describe, expect, test } from "bun:test";
import {
  drawAnnotation,
  ellipseOf,
  needsRedactionCells,
  type RedactionCells,
  penPathData,
  REDACT_SOLID_FILL,
  redactStyleOf,
  tracePen,
} from "../src/editor/annotations";
import { REDACT_OPTIONS, TOOLS, toolForKey } from "../src/editor/screenshot/constants";
import {
  constrainSquare,
  extendPen,
  isMeaningfulDraft,
  moveAnnotation,
  PEN_MAX_POINTS,
  selectionRect,
} from "../src/editor/screenshot/geometry";
import type { AnnotationItem } from "../src/lib/types";

type Call = [name: string, args: unknown[]];

function recorder() {
  const calls: Call[] = [];
  const state: Record<string | symbol, unknown> = {};
  const ctx = new Proxy(state, {
    get(target, key) {
      if (key in target) return target[key];
      return (...args: unknown[]) => {
        calls.push([String(key), args]);
      };
    },
    set(target, key, value) {
      target[key] = value;
      calls.push([`set:${String(key)}`, [value]]);
      return true;
    },
  });
  return { ctx: ctx as unknown as CanvasRenderingContext2D, calls };
}

const names = (calls: Call[]) => calls.map(([n]) => n);
const argsOf = (calls: Call[], name: string) => calls.filter(([n]) => n === name).map(([, a]) => a);

function mark(patch: Partial<AnnotationItem>): AnnotationItem {
  return {
    id: "m",
    kind: "rect",
    x1: 0.1,
    y1: 0.2,
    x2: 0.5,
    y2: 0.6,
    color: "#FF453A",
    stroke_width: 4,
    ...patch,
  };
}

const redact = (patch: Partial<AnnotationItem> = {}) => mark({ kind: "blur", ...patch });

const W = 1440;
const H = 900;
const U = 1;

describe("ellipse", () => {
  test("ellipseOf is the box inscribed between the two corners, either drag direction", () => {
    const e = ellipseOf(mark({ kind: "ellipse", x1: 0.5, y1: 0.6, x2: 0.1, y2: 0.2 }), W, H);
    expect(e.cx).toBeCloseTo(0.3 * W, 6);
    expect(e.cy).toBeCloseTo(0.4 * H, 6);
    expect(e.rx).toBeCloseTo(0.2 * W, 6);
    expect(e.ry).toBeCloseTo(0.2 * H, 6);
  });

  test("Shift constrains the drag to a true circle in pixels and stays on the image", () => {
    const sq = constrainSquare(0.2, 0.2, 0.6, 0.3, W, H);
    expect((sq.x - 0.2) * W).toBeCloseTo((sq.y - 0.2) * H, 6);
    expect((sq.x - 0.2) * W).toBeCloseTo(0.4 * W, 6);

    const up = constrainSquare(0.5, 0.5, 0.45, 0.1, W, H);
    expect(up.x).toBeLessThan(0.5);
    expect(up.y).toBeLessThan(0.5);
    expect((0.5 - up.x) * W).toBeCloseTo((0.5 - up.y) * H, 6);

    const edge = constrainSquare(0.9, 0.5, 1, 1, W, H);
    expect(edge.x).toBeLessThanOrEqual(1);
    expect(edge.y).toBeLessThanOrEqual(1);
    expect((edge.x - 0.9) * W).toBeCloseTo((edge.y - 0.5) * H, 6);
  });

  test("exports as a stroked Canvas2D ellipse in the mark colour", () => {
    const { ctx, calls } = recorder();
    const a = mark({ kind: "ellipse" });
    drawAnnotation(ctx, a, W, H, null);
    const [args] = argsOf(calls, "ellipse");
    const e = ellipseOf(a, W, H);
    expect(args).toEqual([e.cx, e.cy, e.rx, e.ry, 0, 0, Math.PI * 2]);
    expect(names(calls)).toContain("stroke");
    expect(names(calls)).not.toContain("fill");
    expect(argsOf(calls, "set:strokeStyle")).toContainEqual(["#FF453A"]);
  });

  test("selection hugs the ellipse bounds", () => {
    const r = selectionRect(mark({ kind: "ellipse" }), W, H, U);
    expect(r.x).toBeCloseTo(0.1 * W, 6);
    expect(r.w).toBeCloseTo(0.4 * W, 6);
  });
});

describe("pen", () => {
  const start = mark({
    kind: "pen",
    x1: 0.2,
    y1: 0.2,
    x2: 0.2,
    y2: 0.2,
    points: [{ x: 0.2, y: 0.2 }],
  });

  test("extendPen grows the bounds and drops jitter below the minimum step", () => {
    const jitter = extendPen(start, 0.2001, 0.2001, W, H, U);
    expect(jitter).toBe(start);
    const a = extendPen(extendPen(start, 0.4, 0.1, W, H, U), 0.1, 0.5, W, H, U);
    expect(a.points).toEqual([
      { x: 0.2, y: 0.2 },
      { x: 0.4, y: 0.1 },
      { x: 0.1, y: 0.5 },
    ]);
    expect([a.x1, a.y1, a.x2, a.y2]).toEqual([0.1, 0.1, 0.4, 0.5]);
    expect(isMeaningfulDraft(a, W, H, U)).toBe(true);
    expect(isMeaningfulDraft(start, W, H, U)).toBe(false);
  });

  test("a stroke stops growing at the point cap", () => {
    const full = mark({
      kind: "pen",
      points: Array.from({ length: PEN_MAX_POINTS }, (_, i) => ({ x: i / PEN_MAX_POINTS, y: 0 })),
    });
    expect(extendPen(full, 0.9, 0.9, W, H, U)).toBe(full);
  });

  test("the SVG path and the Canvas2D export trace the same smoothed curve", () => {
    const points = [
      { x: 0, y: 0 },
      { x: 0.5, y: 0 },
      { x: 0.5, y: 0.5 },
      { x: 1, y: 1 },
    ];
    expect(penPathData(points, 100, 100)).toBe("M0 0 Q50 0 50 25 Q50 50 75 75 L100 100");
    const calls: Call[] = [];
    tracePen(
      {
        moveTo: (...a) => calls.push(["moveTo", a]),
        lineTo: (...a) => calls.push(["lineTo", a]),
        quadraticCurveTo: (...a) => calls.push(["quadraticCurveTo", a]),
      },
      points,
      100,
      100,
    );
    expect(calls).toEqual([
      ["moveTo", [0, 0]],
      ["quadraticCurveTo", [50, 0, 50, 25]],
      ["quadraticCurveTo", [50, 50, 75, 75]],
      ["lineTo", [100, 100]],
    ]);
    expect(penPathData([{ x: 0.25, y: 0.5 }], 100, 100)).toBe("M25 50 L25 50");
    expect(penPathData([], 100, 100)).toBe("");
  });

  test("exports as a crisp round-capped Canvas2D stroke over its drop shadow", () => {
    const { ctx, calls } = recorder();
    const a = mark({
      kind: "pen",
      points: [
        { x: 0.1, y: 0.1 },
        { x: 0.3, y: 0.2 },
        { x: 0.5, y: 0.4 },
      ],
    });
    drawAnnotation(ctx, a, W, H, null);
    expect(argsOf(calls, "set:lineCap")).toContainEqual(["round"]);
    expect(argsOf(calls, "set:lineJoin")).toContainEqual(["round"]);
    expect(argsOf(calls, "set:lineWidth")).toContainEqual([4 * 1.5 * U]);
    const order = names(calls).filter((n) =>
      ["beginPath", "moveTo", "quadraticCurveTo", "lineTo", "stroke"].includes(n),
    );
    const trace = ["beginPath", "moveTo", "quadraticCurveTo", "lineTo", "stroke"];
    expect(order).toEqual([...trace, ...trace]);
    expect(argsOf(calls, "set:strokeStyle").at(-1)).toEqual(["#FF453A"]);
  });

  test("a pen without points draws nothing", () => {
    const { ctx, calls } = recorder();
    drawAnnotation(ctx, mark({ kind: "pen" }), W, H, null);
    expect(names(calls)).not.toContain("stroke");
  });

  test("moving a pen mark moves every point with its bounds", () => {
    const a = mark({
      kind: "pen",
      points: [
        { x: 0.1, y: 0.2 },
        { x: 0.5, y: 0.6 },
      ],
    });
    const moved = moveAnnotation(a, 0.1, -0.1);
    expect(moved.points?.[0]?.x).toBeCloseTo(0.2, 9);
    expect(moved.points?.[0]?.y).toBeCloseTo(0.1, 9);
    expect(moved.points?.[1]?.x).toBeCloseTo(0.6, 9);
    expect(moved.x1).toBeCloseTo(0.2, 9);
    expect(moveAnnotation(mark({}), 0.1, 0).points).toBeUndefined();
  });
});

describe("redact styles", () => {
  const derived = {
    pixelate: { tag: "pixelate" },
    blur: { tag: "blur" },
  } as unknown as RedactionCells;

  test("existing projects default to pixelate; legacy text and redact_style both read", () => {
    expect(redactStyleOf(redact())).toBe("pixelate");
    expect(redactStyleOf(redact({ text: "blur" }))).toBe("blur");
    expect(redactStyleOf(redact({ text: "solid" }))).toBe("solid");
    expect(redactStyleOf(redact({ text: "nonsense" }))).toBe("pixelate");
    expect(redactStyleOf(redact({ redact_style: "solid", text: "blur" }))).toBe("solid");
  });

  test("pixelate and blur paint their cells clipped to the box, stretched over the image", () => {
    for (const style of ["pixelate", "blur"] as const) {
      const { ctx, calls } = recorder();
      drawAnnotation(ctx, redact({ redact_style: style }), W, H, derived);
      expect(names(calls)).toContain("clip");
      const [args] = argsOf(calls, "drawImage");
      expect(args?.[0]).toBe(derived[style]);
      expect(args?.slice(1)).toEqual([0, 0, W, H]);
      expect(argsOf(calls, "set:imageSmoothingEnabled")).toContainEqual([style === "blur"]);
    }
  });

  test("solid is an opaque black box and never samples the image", () => {
    const { ctx, calls } = recorder();
    const a = redact({ redact_style: "solid" });
    drawAnnotation(ctx, a, W, H, derived);
    expect(names(calls)).not.toContain("drawImage");
    expect(argsOf(calls, "set:fillStyle")).toContainEqual([REDACT_SOLID_FILL]);
    expect(REDACT_SOLID_FILL).toBe("#000000");
    const [box] = argsOf(calls, "fillRect");
    [0.1 * W, 0.2 * H, 0.4 * W, 0.4 * H].forEach((v, i) => expect(box?.[i]).toBeCloseTo(v, 6));
  });

  test("redaction cells are only built when a pixelate or blur redaction needs them", () => {
    expect(needsRedactionCells([redact({ redact_style: "solid" }), mark({})])).toBe(false);
    expect(needsRedactionCells([redact()])).toBe(true);
    expect(needsRedactionCells([redact({ redact_style: "blur" })])).toBe(true);
    expect(needsRedactionCells([])).toBe(false);
  });

  test("the inspector offers all three styles", () => {
    expect(REDACT_OPTIONS.map((o) => o.value)).toEqual(["pixelate", "blur", "solid"]);
  });
});

describe("toolbar parity with Quick Annotate", () => {
  test("single-key shortcuts match Quick Annotate", () => {
    expect(toolForKey("v")).toBe("select");
    expect(toolForKey("a")).toBe("arrow");
    expect(toolForKey("r")).toBe("rect");
    expect(toolForKey("o")).toBe("ellipse");
    expect(toolForKey("p")).toBe("pen");
    expect(toolForKey("t")).toBe("text");
    expect(toolForKey("n")).toBe("step");
    expect(toolForKey("b")).toBe("blur");
  });

  test("every tool has a unique key", () => {
    const keys = TOOLS.map((t) => t.key);
    expect(new Set(keys).size).toBe(keys.length);
  });
});
