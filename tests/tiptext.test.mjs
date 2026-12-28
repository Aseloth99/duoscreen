import test from "node:test";
import assert from "node:assert/strict";
import { lib } from "./load.mjs";

const { tipText, tipTop } = await lib("tiptext");
const ZW = "\u200b";

test("tooltip text: a long path may wrap after its slashes, short words and sentences stay as they are", () => {
  const path = "C:\\Users\\ornek\\AppData\\Local\\Programs\\Python\\Python313\\python.exe";
  assert.equal(tipText(path).replaceAll(ZW, ""), path);
  assert.equal(tipText(path).split(ZW).length, 9);
  assert.equal(tipText("\\\\sunucu\\ortak\\klasor\\dosya-adi.txt").split(ZW)[0], "\\\\", "a share's two backslashes stay together");
  for (const s of ["12 MB/sn", "Bir cümle, içinde / işareti olan.", "a\nb"]) assert.equal(tipText(s), s);
});

test("tooltip text: a very long line is cut, the lines after it stay", () => {
  const [first, second] = tipText(`${"x".repeat(5000)}\nexplorer.exe`).split("\n");
  assert.equal(first.length, 501);
  assert.ok(first.endsWith("…"));
  assert.equal(second, "explorer.exe");
});

test("tooltip place: below, above when there is no room, and never outside the frame", () => {
  const frame = { top: 10, bottom: 500 };
  assert.equal(tipTop({ top: 100, bottom: 120 }, 80, frame, 8), 128);
  assert.equal(tipTop({ top: 400, bottom: 420 }, 80, frame, 8), 312);
  assert.equal(tipTop({ top: 100, bottom: 120 }, 60, frame, 8, true), 32, "charts ask for above");
  assert.equal(tipTop({ top: 40, bottom: 60 }, 60, frame, 8, true), 68, "no room above: below after all");
  assert.equal(tipTop({ top: 200, bottom: 300 }, 300, frame, 8), 200, "fits on neither side: the bottom edge holds");
  assert.equal(tipTop({ top: 200, bottom: 300 }, 900, frame, 8), 10, "taller than the frame: from its top");
});
