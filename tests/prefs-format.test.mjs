import test from "node:test";
import assert from "node:assert/strict";
import { lib } from "./load.mjs";

const prefs = await lib("prefs");
const f = await lib("format");

test("theme order is System, Dark, Light; the quick button flips what is shown", () => {
  assert.deepEqual([...prefs.THEME_MODES], ["system", "dark", "light"]);
  assert.equal(prefs.resolveTheme("system", true), "dark");
  assert.equal(prefs.resolveTheme("system", false), "light");
  assert.equal(prefs.resolveTheme("dark", false), "dark");
  assert.equal(prefs.toggledTheme("dark"), "light");
  assert.equal(prefs.toggledTheme("light"), "dark");
});

test("language: system detection, resolution and the family's labels", () => {
  assert.equal(prefs.detectSystemLang("tr-TR"), "tr");
  assert.equal(prefs.detectSystemLang("en-GB"), "en");
  assert.equal(prefs.detectSystemLang(undefined), "en");
  assert.equal(prefs.resolveLang("auto", "tr"), "tr");
  assert.equal(prefs.resolveLang("en", "tr"), "en");
  assert.deepEqual([...prefs.LANG_PREFS], ["auto", "tr", "en"]);
  assert.equal(prefs.langChoiceLabel("auto", "Otomatik (Sistem)", "tr"), "Otomatik (Sistem - TR · Türkçe)");
  assert.equal(prefs.langChoiceLabel("en", "Auto (System)", "tr"), "US · English");
});

test("percent sign goes first in Turkish; loss keeps one decimal below 10", () => {
  assert.equal(f.pctText(5, "tr"), "%5");
  assert.equal(f.pctText(5, "en"), "5%");
  assert.equal(f.lossPct(0, "tr"), "%0");
  assert.equal(f.lossPct(0.06, "en"), "0.1%");
  assert.equal(f.lossPct(4.64, "tr"), "%4,6");
  assert.equal(f.lossPct(12.4, "en"), "12%");
  assert.equal(f.lossPct(Number.NaN, "en"), "0%");
});

test("ms / Mbps / resolution", () => {
  assert.equal(f.ms(0, "tr"), "—");
  assert.equal(f.ms(2.44, "tr"), "2,4 ms");
  assert.equal(f.ms(2.44, "en"), "2.4 ms");
  assert.equal(f.ms(27.6, "tr"), "28 ms");
  assert.equal(f.mbps(-1, "tr"), "—");
  assert.equal(f.mbps(18.64, "tr"), "18,6 Mbps");
  assert.equal(f.mbps(18.64, "en"), "18.6 Mbps");
  assert.equal(f.mbps(120.2, "tr"), "120 Mbps");
  assert.equal(f.resolution(1920, 1080), "1920×1080");
  assert.equal(f.resolution(0, 0), "");
});

test("pairing code shows as two groups of three; countdown never negative", () => {
  assert.equal(f.pairCode("482913"), "482 913");
  assert.equal(f.pairCode("482 913"), "482 913");
  assert.equal(f.pairCode("48-29-13"), "482 913");
  assert.equal(f.pairCode("abc"), "abc");
  assert.equal(f.secondsLeft(10_500, 10_000), 1);
  assert.equal(f.secondsLeft(70_000, 10_000), 60);
  assert.equal(f.secondsLeft(5_000, 10_000), 0);
});

test("elapsed clock and fingerprint groups", () => {
  assert.equal(f.elapsed(0, 1000), "0:00");
  assert.equal(f.elapsed(1000, 43_000), "0:42");
  assert.equal(f.elapsed(0 + 1, 1 + 754_000), "12:34");
  assert.equal(f.elapsed(1, 1 + 3_729_000), "1:02:09");
  assert.equal(f.fingerprint("3f9a1c07b2e458d1"), "3F9A 1C07 B2E4 58D1");
  assert.equal(f.fingerprint("3F9A 1C07 B2E4 58D1"), "3F9A 1C07 B2E4 58D1");
  assert.equal(f.fingerprint("abc"), "abc");
});

test("session history: durations as a clock, start times short and local", () => {
  assert.equal(f.duration(0), "0:00");
  assert.equal(f.duration(42.7), "0:42");
  assert.equal(f.duration(5420), "1:30:20");
  assert.equal(f.duration(-3), "0:00");
  const t = new Date(2026, 11, 11, 2, 5).getTime();
  assert.equal(f.when(t, "tr"), "11 Ara 02:05");
  assert.equal(f.when(t, "en"), "11 Dec 02:05");
});

test("Pair by Address accepts IPv4 / host names with an optional port and nothing else", () => {
  for (const ok of ["192.168.1.50", " 192.168.1.50:39501 ", "salon-laptop", "salon-laptop.local:39501", "10.0.0.1"]) {
    assert.notEqual(f.parseAddress(ok), null, ok);
  }
  assert.equal(f.parseAddress(" 192.168.1.50 "), "192.168.1.50");
  for (const bad of ["", "   ", "192.168.1", "192.168.1.256", "192.168.01.5", "1.2.3.4:0", "1.2.3.4:70000", "a b", "http://x", "-host", "host:", "::1"]) {
    assert.equal(f.parseAddress(bad), null, bad);
  }
});

test("ports: whole numbers from 1024 to 65000", () => {
  assert.equal(f.parsePort("39500"), 39500);
  assert.equal(f.parsePort(1024), 1024);
  assert.equal(f.parsePort("65000"), 65000);
  for (const bad of ["1023", "65001", "abc", "", "39500.5", "-1"]) assert.equal(f.parsePort(bad), null, bad);
});

test("Kodla Bağlan: the typed code is grouped as it is typed, and only 9 digits make a code", () => {
  assert.equal(f.groupCode(""), "");
  assert.equal(f.groupCode("48"), "48");
  assert.equal(f.groupCode("4829"), "482-9");
  assert.equal(f.groupCode("482913275"), "482-913-275");
  assert.equal(f.groupCode("482 913 2751"), "482-913-275", "at most 9 digits");
  assert.equal(f.groupCode("a4b8c2-"), "482");
  assert.equal(f.codeDigits("482-913-275"), "482913275");
  assert.equal(f.codeDigits(" 482 913 275 "), "482913275");
  assert.equal(f.codeDigits("482.913_275"), "482913275");
  assert.equal(f.codeDigits("482-913-27"), null);
  assert.equal(f.codeDigits("482-913-2755"), null);
  assert.equal(f.codeDigits("48a913275"), null, "letters are not dropped silently");
  assert.equal(f.codeTimeLeft(10_000 + 581_000, 10_000), "9:41");
  assert.equal(f.codeTimeLeft(5, 10), "0:00");
});
