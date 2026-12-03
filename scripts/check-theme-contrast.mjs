#!/usr/bin/env node
// Contrast audit for site/themes.css. Run: node scripts/check-theme-contrast.mjs
// Exits non-zero when a pair misses its WCAG 2.x target:
//   4.5:1 body text, 3:1 large text / UI component boundaries / focus rings /
//   graphical objects. Semi-transparent tokens are composited over the surface
//   they are drawn on; color-mix(in srgb) is reproduced for the tints app.css uses.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const css = readFileSync(path.join(root, 'site/themes.css'), 'utf8');

// Resolves hex, rgba() and `color-mix(in srgb, A p%, B)` (A and B may be
// var(--tui-x), a colour or `transparent`) against the theme's own tokens.
function parseColor(value, tokens = {}) {
  const v = value.trim();
  const mm = /^color-mix\(\s*in srgb\s*,\s*(.+?)\s+([\d.]+)%\s*,\s*(.+)\)$/.exec(v);
  if (mm) {
    const side = (x) => {
      const ref = /^var\(--tui-([a-z0-9-]+)\)$/.exec(x.trim());
      if (ref) return parseColor(tokens[ref[1]], tokens);
      return x.trim() === 'transparent' ? { r: 0, g: 0, b: 0, a: 0 } : parseColor(x, tokens);
    };
    const [a, b, p] = [side(mm[1]), side(mm[3]), +mm[2] / 100];
    return {
      r: a.r * p + b.r * (1 - p),
      g: a.g * p + b.g * (1 - p),
      b: a.b * p + b.b * (1 - p),
      a: a.a * p + b.a * (1 - p),
    };
  }
  let m = /^#([0-9a-f]{6})$/i.exec(v);
  if (m) {
    const n = parseInt(m[1], 16);
    return { r: (n >> 16) & 255, g: (n >> 8) & 255, b: n & 255, a: 1 };
  }
  m = /^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*(?:,\s*([\d.]+))?\s*\)$/.exec(v);
  if (m) return { r: +m[1], g: +m[2], b: +m[3], a: m[4] === undefined ? 1 : +m[4] };
  throw new Error(`cannot parse colour: ${value}`);
}

function themes() {
  const out = {};
  for (const block of css.matchAll(/\.tui-theme-([a-z-]+)\s*\{([^}]*)\}/g)) {
    const tokens = {};
    for (const decl of block[2].matchAll(/--tui-([a-z0-9-]+)\s*:\s*([^;]+);/g)) tokens[decl[1]] = decl[2].trim();
    out[block[1]] = tokens;
  }
  return out;
}

const over = (top, under) => ({
  r: top.r * top.a + under.r * (1 - top.a),
  g: top.g * top.a + under.g * (1 - top.a),
  b: top.b * top.a + under.b * (1 - top.a),
  a: 1,
});
const mix = (a, pct, b) => ({
  r: a.r * pct + b.r * (1 - pct),
  g: a.g * pct + b.g * (1 - pct),
  b: a.b * pct + b.b * (1 - pct),
  a: 1,
});
const lum = (c) => {
  const f = (v) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b);
};
const ratio = (a, b) => {
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
};

let failures = 0;
const rows = [];
function check(theme, label, fg, bg, min) {
  const r = ratio(fg, bg);
  const ok = r >= min;
  if (!ok) failures += 1;
  rows.push({ theme, label, ratio: r, min, ok });
}

for (const [name, t] of Object.entries(themes())) {
  const c = {};
  for (const [k, v] of Object.entries(t)) if (/^(bg|fg|dim|accent|accent-ink|good|warn|bad|border|selection|surface|surface-2|raised|border-subtle|border-strong|muted|heat-[1-4])$/.test(k)) c[k] = parseColor(v, t);
  const surfaces = ['bg', 'surface', 'surface-2', 'raised', 'selection'];
  const solid = (k, on) => over(c[k], c[on]);

  for (const s of surfaces) {
    check(name, `fg on ${s}`, c.fg, c[s], 4.5);
    check(name, `dim on ${s}`, c.dim, c[s], 4.5);
    check(name, `muted on ${s}`, solid('muted', s), c[s], 4.5);
    check(name, `accent text on ${s}`, c.accent, c[s], 4.5);
    check(name, `good on ${s}`, c.good, c[s], 4.5);
    check(name, `warn on ${s}`, c.warn, c[s], 4.5);
    check(name, `bad on ${s}`, c.bad, c[s], 4.5);
  }
  check(name, 'accent-ink on accent (primary button)', c['accent-ink'], c.accent, 4.5);

  // Disabled controls (WCAG exempts them, but the label must stay legible):
  // plain buttons fade to 60% opacity; primary buttons switch to the raised
  // surface with dim text (see app.css).
  for (const s of ['surface', 'surface-2']) {
    const faded = mix(c.fg, 0.6, c[s]);
    check(name, `disabled label (fg @60%) on ${s}`, faded, c[s], 3);
    // Quiet (dim) and danger buttons are disabled too.
    check(name, `disabled quiet label (dim @75%) on ${s}`, mix(c.dim, 0.75, c[s]), c[s], 3);
    check(name, `disabled danger label (bad @60%) on ${s}`, mix(c.bad, 0.6, c[s]), c[s], 3);
  }
  check(name, 'disabled primary (dim on raised)', c.dim, c.raised, 4.5);

  // UI component boundaries (inputs, selects, checkboxes) and focus ring.
  for (const s of ['bg', 'surface', 'surface-2']) {
    check(name, `input border on ${s}`, c.border, c[s], 3);
    check(name, `focus ring (accent) on ${s}`, c.accent, c[s], 3);
  }

  // Control text on tinted/hovered backgrounds.
  for (const [rate, token] of [['Again', 'bad'], ['Hard', 'warn'], ['Good', 'good'], ['Easy', 'accent']]) {
    const base = c['surface-2'];
    check(name, `rating ${rate} text on tint 9%`, c.fg, mix(c[token], 0.09, base), 4.5);
    check(name, `rating ${rate} text on hover tint 18%`, c.fg, mix(c[token], 0.18, base), 4.5);
  }
  check(name, 'active theme pick (accent on 10% accent mix)', c.accent, mix(c.accent, 0.1, c['surface-2']), 4.5);
  check(name, 'danger button hover (bad on 12% bad over surface)', c.bad, mix(c.bad, 0.12, c.surface), 4.5);
  check(name, 'deck-study hover (accent-ink on accent)', c['accent-ink'], c.accent, 4.5);

  // Heatmap steps sit on the stats panel (surface); non-empty cells are
  // graphical objects and must separate from the panel and from each other.
  const heat = [1, 2, 3, 4].map((i) => c[`heat-${i}`]);
  heat.forEach((h, i) => check(name, `heatmap step ${i + 1} vs panel`, h, c.surface, 3));
  for (let i = 1; i < heat.length; i += 1) {
    check(name, `heatmap step ${i}->${i + 1} adjacent`, heat[i], heat[i - 1], 1.2);
  }
  check(name, 'heatmap empty cell edge (border-subtle) vs panel', over(c['border-subtle'], c.surface), c.surface, 1.15);

  // Card / pane edges are decorative separators; they must at least be visible.
  for (const s of ['bg']) {
    check(name, `card edge (border-subtle over surface) vs ${s}`, over(c['border-subtle'], c.surface), c[s], 1.15);
  }
  check(name, 'raised vs surface-2 (active nav)', c.raised, c['surface-2'], 1.05);
  check(name, 'selected row vs surface', c.selection, c.surface, 1.05);
}

const verbose = process.argv.includes('--all');
for (const r of rows) {
  if (verbose || !r.ok) console.log(`${r.ok ? 'ok  ' : 'FAIL'} ${r.theme.padEnd(14)} ${r.ratio.toFixed(2).padStart(6)} (min ${r.min})  ${r.label}`);
}
console.log(`${rows.length} checks, ${failures} failing`);
process.exit(failures ? 1 : 0);
