// The words all the apps share come from one file and no app says them its own way.
import test from "node:test";
import assert from "node:assert/strict";
import { lib, read } from "./load.mjs";

const { familyEn, familyTr } = await lib("family");
const { dict } = await lib("i18n");
const own = read("src/lib/i18n.ts");

test("the shared words are in both dictionaries as they are", () => {
  assert.deepEqual(Object.keys(familyTr), Object.keys(familyEn));
  for (const [words, texts] of [[familyEn, dict.en], [familyTr, dict.tr]]) {
    for (const [k, v] of Object.entries(words)) assert.equal(texts[k], v, k);
  }
  const again = Object.keys(familyEn).filter((k) => new RegExp(`^\\s+${k}: `, "m").test(own));
  assert.deepEqual(again, [], "said again in i18n.ts");
});

test("one word for one thing: İptal, Denetle, Camgöbeği", () => {
  for (const [k, v] of Object.entries(dict.tr)) {
    assert.doesNotMatch(v, /^Vazgeç$|Küçült \(|Tepsiye Gizle|Güncelleme\S* (otomatik )?kontrol|Kehribar|Zümrüt/i, `${k}: ${v}`);
  }
});
