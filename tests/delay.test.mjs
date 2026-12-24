import test from "node:test";
import assert from "node:assert/strict";
import { lib } from "./load.mjs";

const { delayParts, delayReason } = await lib("delay");
const { dict } = await lib("i18n");

const stages = (prepareMs, networkMs, decodeMs, showMs) => ({ known: true, prepareMs, networkMs, decodeMs, showMs });
const link = (s, over = {}) => ({ stages: s, lateMinute: 0, lossPct: 0, jitterMs: 1, rttMs: 3, ...over });
const session = (over = {}) => ({ path: "lan", encoderSoftware: false, decoder: "Microsoft H.264 (D3D11)", ...over });
const why = (l, s = session()) => delayReason(l, s)?.key ?? null;

test("the parts follow the picture's way and add up; nothing is shown for a side that does not measure", () => {
  const p = delayParts(stages(5, 2, 1, 2));
  assert.deepEqual(p.map((x) => [x.id, x.ms, x.share]), [["prepare", 5, 0.5], ["network", 2, 0.2], ["decode", 1, 0.1], ["show", 2, 0.2]]);
  for (const x of p) for (const l of ["tr", "en"]) assert.ok(dict[l][x.key] && dict[l][x.tip], x.id);
  assert.deepEqual(delayParts({ ...stages(5, 2, 1, 2), known: false }), []);
  assert.deepEqual(delayParts(stages(0, 0, 0, 0)), []);
  assert.deepEqual(delayParts(stages(5, 2, 9, 0)).map((x) => x.id), ["prepare", "network", "decode"], "a phone: the screen is part of decoding");
  assert.equal(why(link({ ...stages(5, 2, 1, 2), known: false })), null);
});

test("a short delay without late pictures needs no advice", () => {
  assert.deepEqual(delayReason(link(stages(6, 20, 4, 8), { lossPct: 2 }), session()), { key: "delaySmooth", tone: "ok" });
  assert.equal(why(link(stages(6, 20, 4, 8), { lossPct: 2, lateMinute: 5 })), "delayShaky", "but late ones do");
});

test("the network: shaky, far away, or fine but too small for the picture", () => {
  const s = stages(7, 40, 5, 8);
  assert.equal(why(link(s, { jitterMs: 12 })), "delayShaky");
  assert.equal(why(link(s, { lossPct: 3 })), "delayShaky");
  assert.equal(why(link(s)), "delayTooBig");
  assert.equal(why(link(s, { rttMs: 60 }), session({ path: "codeDirect" })), "delayFar");
  // late pictures on a shaky network are the network's even when the average is somewhere else
  assert.equal(why(link(stages(20, 10, 5, 8), { lateMinute: 6, jitterMs: 9 })), "delayShaky");
});

test("the two computers: the processor doing the graphics card's work, or a busy graphics card", () => {
  assert.equal(why(link(stages(40, 4, 5, 8))), "delayEncodeBusy");
  assert.equal(why(link(stages(40, 4, 5, 8)), session({ encoderSoftware: true })), "delayEncodeSoftware");
  assert.equal(why(link(stages(7, 4, 40, 8))), "delayDecodeBusy");
  for (const decoder of ["Microsoft H.264 çözücü, yazılımla", "Microsoft H.264 decoder, in software"])
    assert.equal(why(link(stages(7, 4, 40, 8)), session({ decoder })), "delayDecodeSoftware");
  assert.equal(why(link(stages(7, 4, 5, 40))), "delayScreen");
  assert.equal(why(link(stages(16, 12, 14, 13))), "delayMixed");
  assert.equal(why(link(stages(10, 8, 9, 9), { lateMinute: 4 })), "delayLate");
});
