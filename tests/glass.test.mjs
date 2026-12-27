import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { lib, read } from "./load.mjs";

const prefs = await lib("prefs");
const root = fileURLToPath(new URL("../", import.meta.url));

/** The rules of a stylesheet as [selector list, body] pairs (comments removed; no nested at-rules are read). */
function rules(css) {
  const flat = css.replace(/\/\*[\s\S]*?\*\//g, "").replace(/@media[^{]*\{([\s\S]*?\})\s*\}/g, "$1");
  return [...flat.matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((m) => [m[1].trim(), m[2]]);
}
const glass = () => rules(read("src/glass.css"));

/** Every stylesheet of the app: base.css, app.css, glass.css and the <style> blocks of the components. */
function allStyles() {
  const out = [["src/base.css", read("src/base.css")], ["src/app.css", read("src/app.css")], ["src/glass.css", read("src/glass.css")]];
  const walk = (dir) => {
    for (const name of readdirSync(dir)) {
      const p = join(dir, name);
      if (statSync(p).isDirectory()) walk(p);
      else if (name.endsWith(".svelte")) {
        for (const m of readFileSync(p, "utf8").matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)) out.push([p, m[1]]);
      }
    }
  };
  walk(join(root, "src"));
  return out;
}

test("glass: only the floating panels blur what is behind them; nothing that scrolls does", () => {
  // A backdrop-filter on the cards made PulseTray's web view redo a blur pass for each of them on every scrolled
  // frame (12.7 ms a frame instead of 1.6 ms over RDP), and wheel scrolling stuttered even at 144 Hz.
  let blurredInGlass = 0;
  for (const [file, css] of allStyles()) {
    const blurred = rules(css)
      .filter(([, body]) => /(^|[\s;])(-webkit-)?backdrop-filter\s*:/.test(body))
      .flatMap(([sel]) => selectors(sel));
    if (file.endsWith("glass.css")) blurredInGlass = blurred.length;
    for (const sel of blurred) {
      assert.match(sel, /\.(tip|dialog|backdrop|menu|ctx|wtoast)\b/, `${file}: ${sel} has a backdrop-filter`);
      assert.doesNotMatch(sel, /\.card\b(?!.*\.dialog)|\bmain\b|\.shell\b|\bli\b|\.row\b|\.cols?\b|\.well\b/, `${file}: ${sel} has a backdrop-filter`);
    }
  }
  assert.ok(blurredInGlass > 0, "the floating panels are still frosted in the glass design");
});

test("glass: the cards keep their translucent fill; the scene is painted by the window and does not move", () => {
  const r = glass();
  const card = r.find(([sel]) => sel.includes(".shell .card"));
  assert.ok(card, "the card rule exists");
  assert.match(card[1], /background:\s*var\(--g-card\)/);
  const shell = r.find(([sel]) => /\.shell$/.test(sel));
  assert.ok(shell && /background:\s*var\(--g-scene\)/.test(shell[1]), "the window paints the scene");
  const css = read("src/glass.css").replace(/\/\*[\s\S]*?\*\//g, "");
  assert.doesNotMatch(css, /animation|@keyframes|transition/, "a static scene: nothing moves");
});

/** "a, :is(b, c)" -> ["a", ":is(b, c)"]: commas outside brackets only. */
function selectors(list) {
  const out = [];
  let depth = 0;
  let cur = "";
  for (const ch of list) {
    if (ch === "(" || ch === "[") depth++;
    if (ch === ")" || ch === "]") depth--;
    if (ch === "," && depth === 0) {
      out.push(cur.trim());
      cur = "";
    } else cur += ch;
  }
  return [...out, cur.trim()].filter(Boolean);
}

test("glass: every rule is behind data-style=\"glass\", so Neumorfik reads none of them", () => {
  for (const [sel] of glass()) {
    for (const one of selectors(sel)) assert.match(one, /^:root\[data-style="glass"\]/, one);
  }
  // every page imports it after app.css, and only applyLook sets the attribute
  for (const [file, up] of [["src/routes/+page.svelte", ".."], ["src/routes/toast/+page.svelte", "../.."], ["src/routes/menu/+page.svelte", "../.."]]) {
    const page = read(file);
    assert.ok(page.indexOf(`import "${up}/app.css"`) >= 0, file);
    assert.ok(page.indexOf(`import "${up}/app.css"`) < page.indexOf(`import "${up}/glass.css"`), file);
    assert.match(page, /applyLook\(document\.documentElement,/, file);
  }
});

// ---------------------------------------------------------------- contrast (WCAG AA for body text: 4.5:1)

function block(selector) {
  const css = read("src/glass.css").replace(/\/\*[\s\S]*?\*\//g, "");
  const i = css.indexOf(selector + " {");
  assert.ok(i >= 0, selector);
  const body = css.slice(i, css.indexOf("}", i));
  const vars = {};
  for (const m of body.matchAll(/(--[\w-]+):\s*([^;]+);/g)) vars[m[1]] = m[2].trim();
  return vars;
}
function color(s) {
  s = s.trim();
  let m = s.match(/^#([0-9a-f]{6})$/i);
  if (m) return [0, 2, 4].map((i) => parseInt(m[1].slice(i, i + 2), 16)).concat(1);
  m = s.match(/^rgba?\(([^)]+)\)$/);
  if (m) {
    const p = m[1].split(",").map((x) => Number(x.trim()));
    return [p[0], p[1], p[2], p[3] ?? 1];
  }
  throw new Error("colour? " + s);
}
const colors = (s) => [...s.matchAll(/#[0-9a-f]{6}\b|rgba?\([^)]+\)/gi)].map((m) => color(m[0]));
const over = (top, bottom) => [0, 1, 2].map((i) => top[i] * top[3] + bottom[i] * (1 - top[3])).concat(1);
function lum([r, g, b]) {
  const c = (v) => ((v /= 255) <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
  return 0.2126 * c(r) + 0.7152 * c(g) + 0.0722 * c(b);
}
const contrast = (a, b) => {
  const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
};
/** The 999 px inset fill of a shadow token (the colour a small control or a well paints). */
const fill = (shadow) => color(shadow.match(/inset 0 0 0 999px (rgba?\([^)]+\)|#[0-9a-f]{6})/i)[1]);

for (const [theme, selector] of [
  ["light", ':root[data-style="glass"]:not([data-theme="dark"])'],
  ["dark", ':root[data-style="glass"][data-theme="dark"]'],
]) {
  test(`glass ${theme}: every text colour keeps 4.5:1 on the scene, the cards, the wells and the buttons`, () => {
    const v = block(selector);
    // the scene at its strongest spots: each glow at its centre (full strength) over both ends of the base, with
    // any other glow's edge on top (a third of its strength: in a 620x480 window the glows reach into each other)
    const scene = colors(v["--g-scene"]);
    const bases = scene.filter((c) => c[3] === 1);
    const glows = scene.filter((c) => c[3] < 1);
    assert.equal(bases.length, 2);
    assert.ok(glows.length >= 4);
    const spots = [...bases];
    for (const b of bases) {
      for (const g of glows) {
        spots.push(over(g, b));
        for (const h of glows) if (h !== g) spots.push(over([h[0], h[1], h[2], h[3] / 3], over(g, b)));
      }
    }
    const surfaces = [];
    for (const s of spots) {
      surfaces.push(["scene", s]);
      surfaces.push(["well on the scene", over(fill(v["--inset-sm"]), s)]);
      for (const c of colors(v["--g-pop"])) {
        const pop = over(c, s);
        surfaces.push(["dialog", pop]);
        surfaces.push(["dialog well", over(fill(v["--inset-sm"]), pop)]);
        surfaces.push(["dialog button", over(fill(v["--raised-sm"]), pop)]);
        surfaces.push(["dialog button hover", over(fill(v["--raised-sm-hover"]), pop)]);
      }
      for (const c of colors(v["--g-card"])) {
        const card = over(c, s);
        surfaces.push(["card", card]);
        surfaces.push(["well", over(fill(v["--inset-sm"]), card)]);
        surfaces.push(["deep well", over(fill(v["--inset"]), card)]);
        surfaces.push(["button", over(fill(v["--raised-sm"]), card)]);
        surfaces.push(["button hover", over(fill(v["--raised-sm-hover"]), card)]);
      }
    }
    // where each text colour is used (hints and labels sit on the bare scene too: title bar, Settings tabs, the Esc
    // and fingerprint lines; muted text is never on a raised button, only icons are; a hovered button keeps --text;
    // the red "Forget" button and the address hint are in dialogs)
    const dialog = ["dialog", "dialog well", "dialog button", "dialog button hover"];
    const ON = {
      "--text": ["scene", "well on the scene", "card", "well", "deep well", "button", "button hover", ...dialog],
      "--muted": ["scene", "well on the scene", "card", "well", "deep well", "dialog", "dialog well"],
      "--accent-text": ["card", "well", "deep well", "dialog", "dialog well"],
      "--ok-text": ["card", "well", "dialog"],
      "--warn-text": ["card", "well", "dialog"],
      "--bad-text": ["scene", "card", "well", ...dialog],
    };
    // the colour's text shade comes from prefs.ts (inline on <html>): each of the ten is measured
    const accents = Object.entries(prefs.ACCENTS).map(([k, a]) => [`--accent-text (${k})`, a[theme].text]);
    const texts = Object.entries(ON).flatMap(([name, where]) =>
      name === "--accent-text" ? accents.map(([n, c]) => [n, c, where]) : [[name, v[name], where]],
    );
    for (const [name, value, where] of texts) {
      const fg = color(value);
      const mine = surfaces.filter(([kind]) => where.includes(kind));
      const worst = mine.reduce((w, s) => (contrast(fg, s[1]) < contrast(fg, w[1]) ? s : w));
      const c = contrast(fg, worst[1]);
      assert.ok(c >= 4.5, `${theme} ${name} ${value}: ${c.toFixed(2)}:1 on the ${worst[0]} (rgb ${worst[1].slice(0, 3).map(Math.round)})`);
    }
  });
}

test("glass: the accents and the status colours stay the Neumorphic ones (only text shades change)", () => {
  const css = read("src/glass.css").replace(/\/\*[\s\S]*?\*\//g, "");
  assert.doesNotMatch(css, /--(accent|accent-2|accent-fill|accent-text|ok|warn|bad|on-accent):/, "colours are not redefined");
  const hover = glass().find(([sel]) => sel.includes(".btn:not(.primary):hover"));
  assert.ok(hover && /color:\s*var\(--text\)/.test(hover[1]), "hovered buttons keep the text colour (see the contrast test)");
  const light = block(':root[data-style="glass"]:not([data-theme="dark"])');
  const dark = block(':root[data-style="glass"][data-theme="dark"]');
  assert.deepEqual(Object.keys(light).sort(), Object.keys(dark).sort(), "both themes define the same tokens");
});

test("the design setting: Neumorfik is the default, anything unknown is Neumorfik, Cam sets data-style", () => {
  assert.deepEqual([...prefs.DESIGNS], ["neumorphic", "glass"]);
  for (const v of [undefined, null, "", "Glass", "frosted", 7]) assert.equal(prefs.resolveDesign(v), "neumorphic", String(v));
  assert.equal(prefs.resolveDesign("glass"), "glass");
  const props = {};
  const el = { dataset: {}, style: { setProperty: (k, v) => (props[k] = v) } };
  prefs.applyLook(el, "dark", "glass", "rose");
  assert.equal(el.dataset.style, "glass");
  assert.equal(el.dataset.theme, "dark");
  assert.equal(props["--accent"], prefs.ACCENTS.rose.dark.accent);
  assert.equal(props["--accent-text"], prefs.ACCENTS.rose.dark.text);
  prefs.applyLook(el, "light", "neumorphic", "nonsense");
  assert.equal("style" in el.dataset, false, "Neumorfik has no attribute at all");
  assert.equal(props["--accent"], prefs.ACCENTS.teal.light.accent, "an unknown colour is the default");
});

// ---------------------------------------------------------------- the colours on the Neumorphic surfaces

test("neumorphic: every colour keeps 4.5:1 as text on the page and in wells, and its button text on its fill", () => {
  const css = (read("src/base.css") + read("src/app.css")).replace(/\/\*[\s\S]*?\*\//g, "");
  const tokens = (sel) => {
    const i = css.indexOf(sel + " {");
    const body = css.slice(i, css.indexOf("}", i));
    return Object.fromEntries([...body.matchAll(/(--[\w-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));
  };
  const light = tokens(":root");
  const dark = tokens(':root[data-theme="dark"]');
  for (const [theme, v] of [["light", light], ["dark", { ...light, ...dark }]]) {
    // the page, a raised card (same colour) and an inset well (the page darkened a little by its inner shadow)
    const bg = color(v["--bg"]);
    const lo = color(v["--lo"]);
    const well = over([...lo.slice(0, 3), 0.35], bg);
    for (const [name, a] of Object.entries(prefs.ACCENTS)) {
      const s = a[theme];
      for (const [where, surface] of [["page", bg], ["well", well]]) {
        const c = contrast(color(s.text), surface);
        assert.ok(c >= 4.5, `${theme} ${name} text ${s.text}: ${c.toFixed(2)}:1 on the ${where}`);
      }
      const b = contrast(color(s.onFill), color(s.fill));
      assert.ok(b >= 4.5, `${theme} ${name} button text ${s.onFill} on ${s.fill}: ${b.toFixed(2)}:1`);
    }
    for (const name of ["--text", "--muted"]) {
      const c = contrast(color(v[name]), well);
      assert.ok(c >= 4.5, `${theme} ${name}: ${c.toFixed(2)}:1 in a well`);
    }
  }
});

test("the family's ten colours, in its order, each with all four shades for both themes", () => {
  assert.deepEqual(prefs.ACCENT_ORDER, ["cyan", "blue", "teal", "indigo", "violet", "rose", "orange", "red", "green", "yellow"]);
  for (const a of Object.values(prefs.ACCENTS)) {
    for (const theme of ["light", "dark"]) {
      for (const k of ["accent", "fill", "onFill", "text"]) assert.match(a[theme][k], /^#[0-9a-f]{6}$/);
    }
  }
});
