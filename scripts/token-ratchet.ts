import { readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";
import { OUTPUTS, staleOutputs } from "./gen-tokens";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const BASELINE = join(ROOT, "tokens/ratchet-baseline.json");
const LEGACY_CSS = "src/styles/app.css";

export interface Finding {
  file: string;
  line: number;
  rule: string;
  text: string;
}

export interface LegacyCounts {
  colorLiterals: number;
  fontSizeLiterals: number;
}

const SF_FONT = /\bSF[\s-]?(Pro|Mono|Compact)\b|SFMono/;
const COLOR_LITERAL = /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch|oklab|lab|lch|hwb)\(/g;
const RAW_PALETTE =
  /\b(?:bg|text|border|ring|fill|stroke|outline|from|to|via|shadow|decoration|divide|accent|caret)-(?:black|white|slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)(?:-\d{2,3})?\b/;
const HALF_PX_TEXT = /text-\[\d+\.5px\]|fontSize:\s*\d+\.5\b|font-size:\s*\d+\.5px/;
const FONT_SIZE_LITERAL = /font-size:\s*\d+(?:\.\d+)?px/g;
const TRANSITION_ALL = /\btransition(?:-property)?:\s*all\b/;
const EASE_IN_ONLY = /(?:^|[\s,(])ease-in(?![-a-z])/;

function walk(dir: string, out: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

function lineOf(source: string, index: number): number {
  return source.slice(0, index).split("\n").length;
}

function eachMatch(file: string, source: string, re: RegExp, rule: string, out: Finding[]) {
  const lines = source.split("\n");
  lines.forEach((text, i) => {
    if (re.test(text)) out.push({ file, line: i + 1, rule, text: text.trim() });
  });
}

function isNativeTag(tag: ts.JsxTagNameExpression): boolean {
  if (ts.isIdentifier(tag)) return /^[a-z]/.test(tag.text);
  if (ts.isPropertyAccessExpression(tag))
    return ts.isIdentifier(tag.expression) && ["m", "motion"].includes(tag.expression.text);
  return false;
}

export function nativeTitleAttributes(file: string, source: string): Finding[] {
  const sf = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const out: Finding[] = [];
  const visit = (node: ts.Node) => {
    if (
      (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) &&
      isNativeTag(node.tagName)
    ) {
      for (const attr of node.attributes.properties) {
        if (ts.isJsxAttribute(attr) && attr.name.getText(sf) === "title") {
          out.push({
            file,
            line: lineOf(source, attr.getStart(sf)),
            rule: "native-title",
            text: `<${node.tagName.getText(sf)} title=…> — wrap the element in <Hint label=…> instead`,
          });
        }
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return out;
}

export function legacyCounts(css: string): LegacyCounts {
  return {
    colorLiterals: css.match(COLOR_LITERAL)?.length ?? 0,
    fontSizeLiterals: css.match(FONT_SIZE_LITERAL)?.length ?? 0,
  };
}

export function scan(root = ROOT): { findings: Finding[]; legacy: LegacyCounts } {
  const findings: Finding[] = [];
  const files = walk(join(root, "src"));
  for (const abs of files) {
    const file = relative(root, abs);
    const source = readFileSync(abs, "utf8");
    eachMatch(file, source, SF_FONT, "sf-font", findings);
    eachMatch(file, source, HALF_PX_TEXT, "half-pixel-type", findings);
    if (file.endsWith(".css")) {
      eachMatch(file, source, TRANSITION_ALL, "no-transition-all", findings);
      eachMatch(file, source, EASE_IN_ONLY, "no-ease-in", findings);
    }
    if (file.endsWith(".tsx")) findings.push(...nativeTitleAttributes(file, source));
    const owned = file.startsWith("src/components/ui/") || file === OUTPUTS.css;
    if (owned) {
      eachMatch(
        file,
        source,
        file === OUTPUTS.css ? /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?)\(/ : COLOR_LITERAL,
        "raw-color",
        findings,
      );
      eachMatch(file, source, RAW_PALETTE, "raw-palette", findings);
    }
  }
  const legacy = legacyCounts(readFileSync(join(root, LEGACY_CSS), "utf8"));
  return { findings, legacy };
}

export function ratchetErrors(current: LegacyCounts, baseline: LegacyCounts): string[] {
  return (Object.keys(baseline) as (keyof LegacyCounts)[])
    .filter((k) => current[k] > baseline[k])
    .map((k) => `${LEGACY_CSS}: ${k} went up from ${baseline[k]} to ${current[k]}`);
}

function readBaseline(): LegacyCounts {
  return JSON.parse(readFileSync(BASELINE, "utf8")) as LegacyCounts;
}

if (import.meta.main) {
  const { findings, legacy } = scan();
  const stale = staleOutputs();
  const baseline = readBaseline();
  const errors = [
    ...findings.map((f) => `${f.file}:${f.line} [${f.rule}] ${f.text}`),
    ...stale.map((k) => `${OUTPUTS[k]} is stale — run \`bun run tokens:gen\``),
    ...ratchetErrors(legacy, baseline),
  ];
  if (process.argv.includes("--update") && errors.length === 0) {
    writeFileSync(BASELINE, `${JSON.stringify(legacy, null, 2)}\n`);
  }
  if (errors.length > 0) {
    for (const e of errors) console.error(e);
    process.exit(1);
  }
  const lower = (Object.keys(baseline) as (keyof LegacyCounts)[]).filter(
    (k) => legacy[k] < baseline[k],
  );
  if (lower.length && !process.argv.includes("--update"))
    console.warn(
      `Legacy literals went down (${lower.map((k) => `${k} ${baseline[k]}→${legacy[k]}`).join(", ")}). Run \`bun run tokens:check --update\` to lock it in.`,
    );
  console.warn(
    `tokens:check ok · ${LEGACY_CSS}: ${legacy.colorLiterals} colour / ${legacy.fontSizeLiterals} font-size literals (ceiling ${baseline.colorLiterals} / ${baseline.fontSizeLiterals})`,
  );
}
