import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

export interface SpringToken {
  stiffness: number;
  damping: number;
  mass: number;
}

interface TextStep {
  size: number;
  line: number;
  tracking: string;
}

export interface DesignTokens {
  name: string;
  font: Record<"sans" | "display" | "mono" | "serif", string[]>;
  text: Record<string, TextStep>;
  radius: Record<string, { px: number; role: string }>;
  control: Record<string, number>;
  spring: Record<string, SpringToken>;
  ease: Record<string, [number, number, number, number]>;
  duration: Record<string, number>;
  color: Record<"dark" | "light", Record<string, string>>;
  semantic: Record<string, string>;
  overlay: string[];
}

const ROOT = fileURLToPath(new URL("..", import.meta.url));

export const OUTPUTS = {
  css: "src/styles/tokens.css",
  motion: "src/lib/motionTokens.ts",
  overlay: "tokens/overlay-tokens.css",
} as const;

export function loadTokens(path = `${ROOT}tokens/design-tokens.json`): DesignTokens {
  return JSON.parse(readFileSync(path, "utf8")) as DesignTokens;
}

const isShadow = (role: string) =>
  role.startsWith("shadow-") || role.startsWith("elev-") || role.endsWith("-ring");

export function springCurve(s: SpringToken, steps = 24): { durationMs: number; points: number[] } {
  const dt = 1 / 1000;
  const xs: number[] = [];
  let x = 0;
  let v = 0;
  let settledAt = 0;
  for (let i = 0; i < 4000; i++) {
    const a = (-s.stiffness * (x - 1) - s.damping * v) / s.mass;
    v += a * dt;
    x += v * dt;
    xs.push(x);
    const settled = Math.abs(1 - x) < 0.002 && Math.abs(v) < 0.02;
    if (!settled) settledAt = i + 1;
    else if (i - settledAt > 30) break;
  }
  const durationMs = Math.max(60, Math.ceil(settledAt / 10) * 10);
  const points = Array.from({ length: steps + 1 }, (_, i) => {
    if (i === 0) return 0;
    if (i === steps) return 1;
    const idx = Math.min(xs.length - 1, Math.round((i / steps) * durationMs) - 1);
    return Math.round((xs[idx] ?? 1) * 1000) / 1000;
  });
  return { durationMs, points };
}

const fontStack = (list: string[]) =>
  list.map((f) => (/^[a-z-]+$/.test(f) ? f : `"${f}"`)).join(", ");

const block = (selector: string, lines: string[]) =>
  `${selector} {\n${lines.map((l) => `  ${l}`).join("\n")}\n}\n`;

function paletteLines(palette: Record<string, string>): string[] {
  return Object.entries(palette).map(([role, value]) => `--${role}: ${value};`);
}

export function renderCss(t: DesignTokens): string {
  const roles = [...new Set([...Object.keys(t.color.dark), ...Object.keys(t.semantic)])].filter(
    (r) => !isShadow(r),
  );
  const springs = Object.entries(t.spring).map(([name, s]) => ({ name, ...springCurve(s) }));
  const staticTheme = [
    "--font-*: initial;",
    ...Object.entries(t.font).map(([k, v]) => `--font-${k}: ${fontStack(v)};`),
    "--text-*: initial;",
    ...Object.entries(t.text).flatMap(([k, s]) => [
      `--text-${k}: ${s.size}px;`,
      `--text-${k}--line-height: ${s.line}px;`,
      `--text-${k}--letter-spacing: ${s.tracking};`,
    ]),
    "--radius-*: initial;",
    ...Object.entries(t.radius).map(([k, r]) => `--radius-${k}: ${r.px}px;`),
    ...Object.entries(t.ease).map(([k, e]) => `--ease-${k}: cubic-bezier(${e.join(", ")});`),
    ...springs.map((s) => `--ease-${s.name}: linear(${s.points.join(", ")});`),
  ];
  const inlineTheme = [
    "--color-*: initial;",
    "--color-transparent: transparent;",
    "--color-current: currentColor;",
    ...roles.map((r) => `--color-${r}: var(--${r});`),
    "--shadow-*: initial;",
    ...Object.keys(t.color.dark)
      .filter((r) => r.startsWith("elev-"))
      .map((r) => `--shadow-${r.slice(5)}: var(--${r});`),
  ];
  const layout = [
    ...Object.entries(t.control).map(([k, v]) => `--${k}: ${v}px;`),
    "--r-shell: 0px;",
    ...Object.entries(t.radius).map(([k, r]) => `--r-${r.role}: var(--radius-${k});`),
    "--radius: var(--radius-lg);",
    ...Object.entries(t.duration).map(([k, v]) => `--dur-${k}: ${v}ms;`),
    "--dur: var(--dur-base);",
    ...springs.map((s) => `--dur-${s.name}: ${s.durationMs}ms;`),
  ];
  const semantic = Object.entries(t.semantic).map(([alias, role]) => `--${alias}: var(--${role});`);
  return [
    '@custom-variant dark (&:where([data-theme="dark"], [data-theme="dark"] *));\n',
    block("@theme static", staticTheme),
    block("@theme inline", inlineTheme),
    block(":root", ["color-scheme: dark;", ...layout, ...paletteLines(t.color.dark), ...semantic]),
    block(':root[data-theme="light"]', ["color-scheme: light;", ...paletteLines(t.color.light)]),
  ].join("\n");
}

function constName(name: string) {
  return `SPRING_${name.toUpperCase()}`;
}

export function renderMotion(t: DesignTokens): string {
  const springs = Object.entries(t.spring).map(
    ([name, s]) =>
      `export const ${constName(name)} = {\n  type: "spring",\n  stiffness: ${s.stiffness},\n  damping: ${s.damping},\n  mass: ${s.mass},\n} as const;\n`,
  );
  const durations = Object.entries(t.duration)
    .map(([k, v]) => `  ${k}: ${v / 1000},`)
    .join("\n");
  return `${springs.join("\n")}\nexport const DURATION_S = {\n${durations}\n} as const;\n`;
}

type Rgba = [number, number, number, number];

export function oklchToRgba(value: string): Rgba {
  const m = /oklch\(\s*([\d.]+)\s+([\d.]+)\s+([\d.]+)\s*(?:\/\s*([\d.]+))?\s*\)/.exec(value);
  if (!m) throw new Error(`not an oklch colour: ${value}`);
  const L = Number(m[1]);
  const C = Number(m[2]);
  const h = (Number(m[3]) * Math.PI) / 180;
  const alpha = m[4] === undefined ? 1 : Number(m[4]);
  const a = C * Math.cos(h);
  const b = C * Math.sin(h);
  const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const mm = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const lin = [
    4.0767416621 * l - 3.3077115913 * mm + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * mm - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * mm + 1.707614701 * s,
  ];
  const [r = 0, g = 0, bl = 0] = lin.map((c) => {
    const v = c <= 0.0031308 ? 12.92 * c : 1.055 * c ** (1 / 2.4) - 0.055;
    return Math.round(Math.max(0, Math.min(1, v)) * 255);
  });
  return [r, g, bl, alpha];
}

function gtkColor(value: string): string {
  const [r, g, b, alpha] = oklchToRgba(value);
  return alpha === 1 ? `rgb(${r}, ${g}, ${b})` : `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

export function renderOverlay(t: DesignTokens): string {
  const lines = (["dark", "light"] as const).flatMap((theme) =>
    t.overlay.map((role) => {
      const value = t.color[theme][role];
      if (!value) throw new Error(`overlay role ${role} missing in ${theme}`);
      return `@define-color reaper_${theme}_${role.replaceAll("-", "_")} ${gtkColor(value)};`;
    }),
  );
  const keys = (["dark", "light"] as const).flatMap((theme) => {
    const palette = t.color[theme];
    const scope = theme === "dark" ? ".reaper-window" : ".reaper-window.theme-light";
    const styles = [
      { selector: ".qa-copy", fill: "ink-1", ink: "canvas", shadow: "elev-key" },
      {
        selector: ".qa-save",
        fill: theme === "dark" ? "well" : "card",
        ink: "ink-1",
        shadow: "elev-key-soft",
      },
      { selector: ".tray-chip.qa-chip", fill: "canvas", ink: "ink-1", shadow: "elev-key-line" },
    ];
    return styles.flatMap(({ selector, fill, ink, shadow }) => {
      const native = `${scope} button${selector}`;
      const shadows = palette[shadow]!.replace(/oklch\([^)]*\)/g, gtkColor);
      return [
        block(native, [
          `min-height: ${t.control["h-ctrl"]}px;`,
          `border-radius: ${t.radius.md?.px}px;`,
          `background-color: ${gtkColor(palette[fill]!)};`,
          `color: ${gtkColor(palette[ink]!)};`,
          `box-shadow: ${shadows};`,
        ]),
        block(`${native}:hover`, [
          `background-color: shade(${gtkColor(palette[fill]!)}, ${theme === "dark" ? 1.15 : 0.97});`,
        ]),
        block(`${native}:focus-visible`, [`outline: 2px solid ${gtkColor(palette.primary!)};`]),
      ];
    });
  });
  return `${[...lines, ...keys].join("\n").trimEnd()}\n`;
}

function formatted(path: string, source: string): string {
  const res = Bun.spawnSync(["bunx", "oxfmt", `--stdin-filepath=${path}`], {
    cwd: ROOT,
    stdin: new TextEncoder().encode(source),
  });
  if (res.exitCode !== 0) throw new Error(`oxfmt failed on ${path}: ${res.stderr.toString()}`);
  return res.stdout.toString();
}

export function renderAll(t: DesignTokens): Record<keyof typeof OUTPUTS, string> {
  return {
    css: formatted(OUTPUTS.css, renderCss(t)),
    motion: formatted(OUTPUTS.motion, renderMotion(t)),
    overlay: renderOverlay(t),
  };
}

export function staleOutputs(t = loadTokens()): string[] {
  const out = renderAll(t);
  return (Object.keys(OUTPUTS) as (keyof typeof OUTPUTS)[]).filter((k) => {
    try {
      return readFileSync(`${ROOT}${OUTPUTS[k]}`, "utf8") !== out[k];
    } catch {
      return true;
    }
  });
}

if (import.meta.main) {
  const t = loadTokens();
  if (process.argv.includes("--check")) {
    const stale = staleOutputs(t);
    if (stale.length) {
      console.error(`Stale token outputs: ${stale.map((k) => OUTPUTS[k]).join(", ")}`);
      console.error("Run `bun run tokens:gen`.");
      process.exit(1);
    }
  } else {
    const out = renderAll(t);
    for (const k of Object.keys(OUTPUTS) as (keyof typeof OUTPUTS)[]) {
      writeFileSync(`${ROOT}${OUTPUTS[k]}`, out[k]);
    }
    console.warn(`Wrote ${Object.values(OUTPUTS).join(", ")}`);
  }
}
