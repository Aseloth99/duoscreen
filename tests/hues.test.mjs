import test from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { lib, read } from "./load.mjs";

const { hue, HUE_NAMES } = await lib("hues");
const luma = (hex) => {
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const contrast = (a, b) => (Math.max(luma(a), luma(b)) + 0.05) / (Math.min(luma(a), luma(b)) + 0.05);

test("icon colours: every one is there for both themes and stands out from the menus of both designs", () => {
  const css = read(existsSync(new URL("../src/base.css", import.meta.url)) ? "src/base.css" : "src/app.css");
  const [light, dark] = [css.slice(0, css.indexOf('[data-theme="dark"]')), css.slice(css.indexOf('[data-theme="dark"]'))];
  for (const [theme, text, behind] of [["light", light, ["#e0e0e0", "#fafafa", "#ececec"]], ["dark", dark, ["#2a2a2a", "#343434", "#232323"]]]) {
    for (const name of HUE_NAMES) {
      const value = new RegExp(`--hue-${name}: (#[0-9a-f]{6});`).exec(text)?.[1];
      assert.ok(value, `${theme}: --hue-${name}`);
      for (const bg of behind) assert.ok(contrast(value, bg) >= 4, `${theme} ${name} on ${bg}: ${contrast(value, bg).toFixed(2)}`);
    }
  }
});

test("icon colours: an icon the table does not know keeps the colour of its text", () => {
  assert.equal(hue("trash"), "var(--hue-red)");
  for (const name of ["x", "check", "down", "constructor", ""]) assert.equal(hue(name), undefined);
});
