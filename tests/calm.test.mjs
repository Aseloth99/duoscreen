import test from "node:test";
import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import { lib, read } from "./load.mjs";

test("decorations rest while nobody is at the window and wake with the first sign of life", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const root = { dataset: {} };
  const heard = {};
  let now = 0;
  const before = { document: globalThis.document, window: globalThis.window, performance: globalThis.performance };
  Object.assign(globalThis, { document: { documentElement: root }, window: { addEventListener: (e, f) => (heard[e] = f) } });
  Object.defineProperty(globalThis, "performance", { value: { now: () => now }, configurable: true, writable: true });
  t.after(() => {
    Object.assign(globalThis, { document: before.document, window: before.window });
    Object.defineProperty(globalThis, "performance", { value: before.performance, configurable: true, writable: true });
  });
  const pass = (ms) => ((now += ms), t.mock.timers.tick(ms));

  (await lib("calm")).calm(12_000);
  pass(11_000);
  assert.equal(root.dataset.calm, undefined);
  heard.pointermove();
  pass(11_000);
  assert.equal(root.dataset.calm, undefined, "a move starts the time again");
  pass(1_000);
  assert.equal(root.dataset.calm, "");
  heard.focus();
  assert.equal(root.dataset.calm, undefined);
  pass(12_000);
  assert.equal(root.dataset.calm, "");
  const css = read(existsSync(new URL("../src/base.css", import.meta.url)) ? "src/base.css" : "src/app.css");
  assert.match(css, /:root\[data-calm\] (:is\()?\.(living|pulse)/);
});
