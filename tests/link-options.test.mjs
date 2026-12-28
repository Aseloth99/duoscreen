import test from "node:test";
import assert from "node:assert/strict";
import { lib } from "./load.mjs";

const link = await lib("link");
const opt = await lib("options");
const { dict } = await lib("i18n");

test("grade bars grow with the grade; tones are ok / warn / bad / muted", () => {
  const order = ["unknown", "poor", "fair", "good", "excellent"];
  const bars = order.map((g) => link.GRADE_BARS[g]);
  assert.deepEqual(bars, [0, 1, 2, 3, 4]);
  assert.equal(link.gradeTone("excellent"), "ok");
  assert.equal(link.gradeTone("good"), "ok");
  assert.equal(link.gradeTone("fair"), "warn");
  assert.equal(link.gradeTone("poor"), "bad");
  assert.equal(link.gradeTone("unknown"), "muted");
  for (const g of order) assert.ok(link.gradeKey(g) in dict.en, g);
});

test("every warning the backend can send has a banner text; none = no banner", () => {
  assert.equal(link.warningKey(""), null);
  for (const w of ["weak24", "highLoss", "highJitter", "lowBandwidth"]) {
    const k = link.warningKey(w);
    assert.ok(k && k in dict.en, w);
  }
  assert.match(dict.tr.warnWeak24, /5 GHz/);
  assert.match(dict.tr.warnWeak24, /kablo/);
});

test("number tones: loss, jitter and RTT thresholds", () => {
  assert.equal(link.lossTone(0), "ok");
  assert.equal(link.lossTone(0.5), "ok");
  assert.equal(link.lossTone(2), "warn");
  assert.equal(link.lossTone(5), "bad");
  assert.equal(link.jitterTone(1), "ok");
  assert.equal(link.jitterTone(6), "warn");
  assert.equal(link.jitterTone(14), "bad");
  assert.equal(link.rttTone(0), "muted");
  assert.equal(link.rttTone(3), "ok");
  assert.equal(link.rttTone(30), "bad");
});

test("phase headings: streaming reads differently on the two sides", () => {
  assert.equal(link.phaseKey("streaming", "sender"), "phaseStreamingSender");
  assert.equal(link.phaseKey("streaming", "receiver"), "phaseStreamingReceiver");
  for (const p of ["idle", "searching", "connecting", "pairing", "paused", "error"]) assert.ok(link.phaseKey(p, "sender") in dict.en, p);
  assert.equal(link.phaseTone("streaming"), "ok");
  assert.equal(link.phaseTone("error"), "bad");
});

test("spark paths: scale from 0 to the max (at least minMax), nothing for fewer than two points", () => {
  assert.deepEqual(link.sparkPaths([], 100, 30), { line: "", area: "", max: 1 });
  assert.equal(link.sparkPaths([5], 100, 30).line, "");
  const p = link.sparkPaths([0, 10], 100, 30, 1);
  assert.equal(p.max, 10);
  assert.equal(p.line, "M0 29 L100 1");
  assert.equal(p.area, "M0 29 L100 1 L100 30 L0 30 Z");
  assert.equal(link.sparkPaths([0.2, 0.2], 100, 30, 10).max, 10, "a flat small line stays low");
  assert.equal(link.sparkPaths([1, Number.NaN, -3, 2], 90, 30).line.split("L").length, 3, "bad values dropped, negatives clamped");
});

const session = (over = {}) => ({
  phase: "idle", peerId: "", peerName: "", peerAddr: "", codec: "", codecNote: "", width: 0, height: 0,
  encoder: "", decoder: "", error: "", errorDetail: "", since: 0, streamHidden: false, ...over,
});
const peer = (id, over = {}) => ({ id, name: id, addr: "192.168.1." + id.length, role: "receiver", paired: false, busy: false, lastSeenMs: 0, ...over });
const trusted = (id, over = {}) => ({ id, name: id, lastAddr: "192.168.1.9", pairedAt: 1, ...over });

test("sender list: paired online first, then new, then paired-but-offline; senders are not listed", () => {
  const rows = opt.peerRows(
    [peer("zeta"), peer("beta", { paired: true }), peer("mainpc", { role: "sender" }), peer("alfa")],
    [trusted("beta"), trusted("offline-one"), trusted("alfa")],
    session(),
  );
  assert.deepEqual(rows.map((r) => r.id), ["alfa", "beta", "zeta", "offline-one"]);
  assert.equal(rows.find((r) => r.id === "alfa").paired, true, "trusted makes a found peer paired");
  assert.equal(rows.find((r) => r.id === "offline-one").online, false);
  assert.equal(rows.find((r) => r.id === "offline-one").addr, "192.168.1.9");
});

test("sender list: the PC of the running session is 'current' and not shown as busy", () => {
  const rows = opt.peerRows([peer("lap", { paired: true, busy: true })], [trusted("lap")], session({ phase: "streaming", peerId: "lap" }));
  assert.equal(rows[0].current, true);
  assert.equal(rows[0].busy, false);
  const idle = opt.peerRows([peer("lap", { paired: true, busy: true })], [trusted("lap")], session());
  assert.equal(idle[0].busy, true);
});

test("the big Start button: needs a paired PC that is online and free", () => {
  assert.deepEqual(opt.startTarget([]), { id: null, reason: "startNeedsPeer" });
  const off = opt.peerRows([], [trusted("lap")], session());
  assert.deepEqual(opt.startTarget(off), { id: null, reason: "startNeedsOnline" });
  const busy = opt.peerRows([peer("lap", { busy: true })], [trusted("lap")], session());
  assert.deepEqual(opt.startTarget(busy), { id: null, reason: "startNeedsOnline" });
  const ok = opt.peerRows([peer("new"), peer("lap")], [trusted("lap")], session());
  assert.deepEqual(opt.startTarget(ok), { id: "lap", reason: null });
  for (const r of ["startNeedsPeer", "startNeedsOnline"]) assert.ok(r in dict.tr);
});

test("an active session (Stop button): streaming / connecting / paused / searching and errors being retried", () => {
  assert.equal(opt.sessionActive(session({ phase: "streaming" })), true);
  assert.equal(opt.sessionActive(session({ phase: "searching" })), true);
  assert.equal(opt.sessionActive(session({ phase: "idle" })), false);
  assert.equal(opt.sessionActive(session({ phase: "pairing" })), false);
  assert.equal(opt.sessionActive(session({ phase: "error", peerId: "x", error: "errNetwork" })), true);
  assert.equal(opt.sessionActive(session({ phase: "error", peerId: "x", error: "errPeerRejected" })), false);
  assert.equal(opt.sessionActive(session({ phase: "error", peerId: "", error: "errNetwork" })), false);
});

test("settings choices: resolution, bitrate, FPS lists and the picked entry", () => {
  assert.equal(opt.resolutionIndex(0, 0), 0);
  assert.equal(opt.resolutionIndex(1920, 1080), 3);
  assert.equal(opt.resolutionIndex(2000, 1200), 3, "an odd stored size shows the nearest smaller choice");
  assert.equal(opt.resolutionIndex(800, 600), opt.RESOLUTIONS.length - 1);
  assert.deepEqual([...opt.FPS_CHOICES], [30, 60, 120]);
  assert.equal(opt.nearestChoice(opt.BITRATE_CHOICES, 40), 40);
  assert.equal(opt.nearestChoice(opt.BITRATE_CHOICES, 5), 10);
  assert.equal(opt.nearestChoice(opt.BITRATE_CHOICES, 120), 150);
  assert.deepEqual(opt.FEC_CHOICES.map((c) => c.id), ["auto", "off", "low", "medium", "high"]);
  for (const c of [...opt.FEC_CHOICES, ...opt.CODEC_CHOICES, ...opt.ROLE_CHOICES]) assert.ok(c.key in dict.en, c.key);
});

test("sender list: \"Wake\" only for a paired PC that is offline and whose network card is known", () => {
  const session = { phase: "idle", peerId: "" };
  const trusted = [
    { id: "a", name: "A", lastAddr: "1.2.3.4", pairedAt: 1, canWake: true },
    { id: "b", name: "B", lastAddr: "1.2.3.5", pairedAt: 1, canWake: false },
  ];
  const online = [{ id: "a", name: "A", addr: "1.2.3.4", role: "receiver", paired: true, busy: false }];
  assert.equal(opt.peerRows([], trusted, session).find((r) => r.id === "a").canWake, true);
  assert.equal(opt.peerRows([], trusted, session).find((r) => r.id === "b").canWake, false);
  assert.equal(opt.peerRows(online, trusted, session).find((r) => r.id === "a").canWake, false, "online: nothing to wake");
});

test("quality presets: Metin / Dengeli / Hareket set codec, FPS and bitrate; anything else is Custom", () => {
  assert.deepEqual(opt.PRESETS.map((p) => p.id), ["text", "balanced", "motion"]);
  for (const p of opt.PRESETS) {
    assert.ok(p.key in dict.en && p.key in dict.tr, p.key);
    assert.ok(opt.FPS_CHOICES.includes(p.maxFps), `${p.id} fps ${p.maxFps} is a choice`);
    assert.ok(opt.BITRATE_CHOICES.includes(p.maxBitrateMbps), `${p.id} bitrate is a choice`);
    assert.ok(opt.CODEC_CHOICES.some((c) => c.id === p.codec), `${p.id} codec is a choice`);
    assert.equal(opt.presetOf(p), p.id);
  }
  assert.equal(opt.presetOf({ codec: "auto", maxFps: 60, maxBitrateMbps: 40 }), "balanced", "the defaults are Dengeli");
  assert.equal(opt.presetOf({ codec: "auto", maxFps: 30, maxBitrateMbps: 40 }), "custom");
  assert.equal(opt.presetOf({ codec: "h264", maxFps: 120, maxBitrateMbps: 150 }), "custom");
  assert.deepEqual(opt.CODEC_CHOICES.map((c) => c.id), ["auto", "sharp", "h264"]);
});

test("monitors: the virtual display is the automatic pick and listed first", () => {
  const mons = [
    { id: "1", name: "Dell", width: 2560, height: 1440, hz: 144, virtual: false, primary: true },
    { id: "3", name: "VDD", width: 1920, height: 1080, hz: 60, virtual: true, primary: false },
    { id: "2", name: "Acer", width: 1920, height: 1080, hz: 60, virtual: false, primary: false },
  ];
  assert.equal(opt.autoCaptureMonitor(mons).id, "3");
  assert.equal(opt.autoCaptureMonitor(mons.filter((m) => !m.virtual)).id, "1");
  assert.equal(opt.autoCaptureMonitor([]), null);
  assert.deepEqual(opt.sortedMonitors(mons).map((m) => m.id), ["3", "1", "2"]);
});

test("the public-network warning: only a public network whose warning was not closed", () => {
  const nets = [{ name: "vEthernet (WSL)", category: "public" }, { name: "Ev-5G", category: "private" }, { name: "Kafe", category: "public" }];
  assert.equal(opt.publicNetwork(nets, []).name, "vEthernet (WSL)");
  assert.equal(opt.publicNetwork(nets, ["vEthernet (WSL)"]).name, "Kafe", "closed for one network, not for the others");
  assert.equal(opt.publicNetwork(nets, ["vEthernet (WSL)", "Kafe"]), null);
  assert.equal(opt.publicNetwork([], []), null);
});

test("connection test verdict: it names the link that limits, and every link kind has a text", () => {
  const L = (linkLocal, linkRemote) => opt.limitingLink({ linkLocal, linkRemote });
  assert.equal(L("ethernet", "wifi5"), "wifi5", "Wi-Fi on the other side limits a cabled PC");
  assert.equal(L("wifi5", "wifi24"), "wifi24", "the weaker band first");
  assert.equal(L("wifi", "wifi5"), "wifi", "an unknown band is not called 5 GHz");
  assert.equal(L("ethernet", "ethernet"), "ethernet");
  assert.equal(L("", "ethernet"), "ethernet");
  assert.equal(L("", ""), "");
  for (const [kind, key] of Object.entries(opt.LINK_KIND_KEY)) {
    assert.ok(key in dict.en && key in dict.tr, `${kind || "unknown"}: ${key}`);
  }
});

// ---------------------------------------------------------------- 1.1.3: what the user asked for after real use

const { read } = await import("./load.mjs");
const { readdirSync } = await import("node:fs");
const wiz = await lib("wizard");

test("setup wizard: every step after the first has Geri to the step before, the role step included", () => {
  assert.deepEqual(wiz.wizardSteps("receiver"), ["role", "pair", "firewall", "test"]);
  assert.deepEqual(wiz.wizardSteps("sender"), ["role", "pair", "virtual", "firewall", "test"]);
  assert.equal(wiz.startStep("none"), 0, "first run: the role cards");
  assert.equal(wiz.startStep("receiver"), 1, "reopened from Settings: pairing");
  for (const role of ["sender", "receiver"]) {
    const steps = wiz.wizardSteps(role);
    for (let i = 1; i < steps.length; i++) assert.equal(wiz.backFrom(i), i - 1, `${role} step ${i + 1}/${steps.length}`);
    // İleri walks through to the end and stops there
    let i = 0;
    for (let n = 1; n < steps.length; n++) assert.equal((i = wiz.nextFrom(i, steps, role)), n);
    assert.equal(wiz.nextFrom(i, steps, role), steps.length - 1);
  }
  assert.equal(wiz.backFrom(0), 0);
  assert.equal(wiz.nextFrom(0, wiz.wizardSteps("none"), "none"), 0, "no role yet: the role step waits for a card");
  // the component: Geri on every step but the first, never disabled at pairing (it was "disabled={i <= 1}"); the
  // role step no longer jumps ahead by itself (Geri from pairing would bounce straight back) and shows the role kept
  const w = read("src/lib/Wizard.svelte");
  assert.doesNotMatch(w, /disabled=\{i <= 1\}/);
  assert.match(w, /\{#if i > 0\}\s*<button class="btn" data-back onclick=\{\(\) => \(i = backFrom\(i\)\)\}/);
  assert.doesNotMatch(w, /\$effect\(\(\) => \{\s*if \(step === "role"/);
  assert.match(w, /<Welcome selected=\{role\} onpicked=\{picked\} \/>/);
  assert.match(read("src/lib/Welcome.svelte"), /onpicked\?\.\(\)/);
});

test("the extra display: Görüntüyü Yeniden Aç sits in the title bar while the picture is closed away from the main page", () => {
  const app = (over = {}) => ({ settings: { role: "receiver" }, firstRun: false, session: { phase: "streaming", streamHidden: true }, ...over });
  assert.equal(opt.pictureClosedElsewhere(app(), "settings", false), true);
  assert.equal(opt.pictureClosedElsewhere(app(), "main", true), true, "the wizard");
  assert.equal(opt.pictureClosedElsewhere(app(), "main", false), false, "the main page has its own big button");
  assert.equal(opt.pictureClosedElsewhere(app({ session: { phase: "streaming", streamHidden: false } }), "settings", false), false);
  assert.equal(opt.pictureClosedElsewhere(app({ session: { phase: "connecting", streamHidden: true } }), "settings", false), false);
  assert.equal(opt.pictureClosedElsewhere(app({ settings: { role: "sender" } }), "settings", false), false);
  assert.equal(opt.pictureClosedElsewhere(null, "settings", false), false);
  assert.match(read("src/lib/TitleBar.svelte"), /store\.run\("show_stream"\)/);
});

const result = (over = {}) => ({
  rttP50Ms: 3, rttP99Ms: 12, jitterMs: 1.5, lossPct: 0.2, throughputMbps: 180, linkLocal: "ethernet", linkRemote: "wifi5",
  grade: "good", preset: "balanced", reasons: [], peerName: "WIN-M18VPLLG427", at: 1, ...over,
});

test("connection test: the weak side is named when it can be told, and said so when it cannot", () => {
  const W = (linkLocal, linkRemote) => opt.weakSide(result({ linkLocal, linkRemote }), "MUSTAFA");
  // the report: this PC on a cable, the laptop on 5 GHz Wi-Fi -> the laptop, by name
  assert.deepEqual(W("ethernet", "wifi5"), { key: "ltWeakOne", name: "WIN-M18VPLLG427", link: "wifi5" });
  assert.deepEqual(W("wifi24", "ethernet"), { key: "ltWeakOne", name: "MUSTAFA", link: "wifi24" });
  assert.deepEqual(W("wifi", "ethernet"), { key: "ltWeakOne", name: "MUSTAFA", link: "wifi" }, "band not known: still the Wi-Fi one");
  // both on Wi-Fi: cannot be told; two different known bands name the weaker one
  assert.deepEqual(W("wifi5", "wifi5"), { key: "ltWeakBoth", name: "", link: "" });
  assert.deepEqual(W("wifi5", "wifi24"), { key: "ltWeakBothBand", name: "WIN-M18VPLLG427", link: "wifi24" });
  assert.deepEqual(W("wifi24", "wifi5"), { key: "ltWeakBothBand", name: "MUSTAFA", link: "wifi24" });
  assert.deepEqual(W("wifi", "wifi24"), { key: "ltWeakBoth", name: "", link: "" }, "an unknown band says nothing");
  // one side not known
  assert.deepEqual(W("", "wifi5"), { key: "ltWeakOneMaybe", name: "WIN-M18VPLLG427", link: "wifi5" });
  assert.deepEqual(W("ethernet", ""), { key: "ltWeakOtherUnknown", name: "WIN-M18VPLLG427", link: "" });
  assert.deepEqual(W("ethernet", "ethernet"), { key: "ltWeakWired", name: "", link: "" });
  assert.deepEqual(W("", ""), { key: "ltWeakUnknown", name: "", link: "" });
  for (const k of ["ltWeakOne", "ltWeakOneMaybe", "ltWeakOtherUnknown", "ltWeakBoth", "ltWeakBothBand", "ltWeakWired", "ltWeakUnknown"]) {
    assert.ok(k in dict.en && k in dict.tr, k);
  }
  assert.equal(dict.tr.ltWeakOne.replace("{name}", "WIN-M18VPLLG427").replace("{link}", dict.tr.linkWifi5), "Zayıf taraf büyük olasılıkla WIN-M18VPLLG427 (5 GHz Wi-Fi).");
});

test("connection test: every reason Rust gives has words, with the same limits as link_verdict", () => {
  const rust = read("crates/duo-core/src/link.rs");
  const fn = rust.slice(rust.indexOf("pub fn verdict_reasons"), rust.indexOf("#[cfg(test)]"));
  const keys = [...fn.matchAll(/\.push\("(\w+)"\)/g)].map((m) => m[1]).sort();
  assert.deepEqual(keys, Object.keys(opt.REASON_KEY).sort());
  for (const k of Object.values(opt.REASON_KEY)) assert.ok(k in dict.en && k in dict.tr, k);
  const limit = (name) => Number(rust.match(new RegExp(`pub const ${name}: f64 = ([\\d.]+);`))[1]);
  const says = (key, tr, en) => {
    assert.ok(dict.tr[key].includes(tr), `tr.${key} says ${tr}: ${dict.tr[key]}`);
    assert.ok(dict.en[key].includes(en), `en.${key} says ${en}: ${dict.en[key]}`);
  };
  says("ltWhySpikesPoor", `${limit("POOR_P99_MS")} ms üstü zayıf`, `over ${limit("POOR_P99_MS")} ms counts as weak`);
  says("ltWhySpikesFair", `${limit("FAIR_P99_MS")} ms üstü orta`, `over ${limit("FAIR_P99_MS")} ms counts as fair`);
  says("ltWhyLossPoor", `%${limit("POOR_LOSS_PCT")} üstü zayıf`, `over ${limit("POOR_LOSS_PCT")}% counts as weak`);
  says("ltWhyLossFair", `%${limit("FAIR_LOSS_PCT")} üstü orta`, `over ${limit("FAIR_LOSS_PCT")}% counts as fair`);
  says("ltWhySlowPoor", `${limit("POOR_MBPS")} Mbps altı zayıf`, `under ${limit("POOR_MBPS")} Mbps counts as weak`);
  says("ltWhySlowFair", `${limit("FAIR_MBPS")} Mbps altı orta`, `under ${limit("FAIR_MBPS")} Mbps counts as fair`);
  says("ltWhyJitterFair", `${limit("FAIR_JITTER_MS")} ms üstü orta`, `over ${limit("FAIR_JITTER_MS")} ms counts as fair`);
  // no angle brackets in what the user reads
  for (const lang of ["en", "tr"]) for (const [k, v] of Object.entries(dict[lang])) if (/^(lt|vd)/.test(k)) assert.doesNotMatch(v, /[<>]/, `${lang}.${k}`);
});

test("connection test: the recommendation answers the numbers, not only the preset", () => {
  // the report: 4 % loss, 519 ms spikes, 87 Mbps -> Metin, but at 20 Mbps with Orta error correction (Metin alone
  // was 60 fps / 40 Mbps / Otomatik, the same as Dengeli apart from the codec)
  const lossy = opt.recommend(result({ grade: "poor", preset: "text", lossPct: 4, rttP99Ms: 519, jitterMs: 6, throughputMbps: 87 }));
  assert.deepEqual(lossy, { preset: "text", codec: "sharp", maxFps: 60, maxBitrateMbps: 20, fec: "medium", adjusted: true });
  // a good 5 GHz link: Dengeli as it is
  assert.deepEqual(opt.recommend(result()), { preset: "balanced", codec: "auto", maxFps: 60, maxBitrateMbps: 40, fec: "auto", adjusted: false });
  // a cable: Hareket as it is
  assert.deepEqual(opt.recommend(result({ grade: "excellent", preset: "motion", throughputMbps: 900, lossPct: 0, rttP99Ms: 1 })), {
    preset: "motion", codec: "h264", maxFps: 120, maxBitrateMbps: 80, fec: "auto", adjusted: false,
  });
  // a weak 2.4 GHz link: the lowest bitrate, 30 fps, Yüksek error correction
  const weak = opt.recommend(result({ grade: "poor", preset: "text", lossPct: 6.4, rttP99Ms: 118, jitterMs: 14.5, throughputMbps: 18 }));
  assert.deepEqual(weak, { preset: "text", codec: "sharp", maxFps: 30, maxBitrateMbps: 10, fec: "high", adjusted: true });
  // a little loss: Düşük; a slow but clean link: a lower cap, 60 fps kept
  assert.equal(opt.recommend(result({ lossPct: 0.8 })).fec, "low");
  assert.deepEqual(opt.recommend(result({ grade: "fair", preset: "text", throughputMbps: 45, lossPct: 0.1 })), {
    preset: "text", codec: "sharp", maxFps: 60, maxBitrateMbps: 20, fec: "auto", adjusted: true,
  });
  // nothing measured (the trains got lost): the safest choice
  assert.equal(opt.recommend(result({ grade: "poor", preset: "text", throughputMbps: 0 })).maxBitrateMbps, 10);
  // always values the Settings page offers, never above the preset, and the picture + parity well inside the speed
  const share = { auto: 0.05, off: 0, low: 0.1, medium: 0.2, high: 0.35 };
  for (const mbps of [5, 25, 60, 87, 150, 300, 900]) {
    for (const lossPct of [0, 0.6, 3, 7]) {
      for (const rttP99Ms of [5, 60, 519]) {
        for (const p of opt.PRESETS) {
          const r = opt.recommend(result({ preset: p.id, throughputMbps: mbps, lossPct, rttP99Ms }));
          assert.ok(opt.BITRATE_CHOICES.includes(r.maxBitrateMbps) && opt.FPS_CHOICES.includes(r.maxFps), JSON.stringify(r));
          assert.ok(opt.FEC_CHOICES.some((c) => c.id === r.fec));
          assert.ok(r.maxBitrateMbps <= p.maxBitrateMbps && r.maxFps <= p.maxFps && r.codec === p.codec);
          if (r.maxBitrateMbps > opt.BITRATE_CHOICES[0]) assert.ok(r.maxBitrateMbps * (1 + share[r.fec]) <= mbps / 2, JSON.stringify([mbps, r]));
          if (lossPct > 2) assert.ok(r.fec === "medium" || r.fec === "high");
        }
      }
    }
  }
});

test("connection test: now and recommended side by side, and when it is in use", () => {
  const now = { codec: "sharp", maxFps: 60, maxBitrateMbps: 40, fec: "auto" };
  const rec = { codec: "sharp", maxFps: 60, maxBitrateMbps: 20, fec: "medium" };
  assert.deepEqual(opt.qualityChanges(now, rec), { codec: false, maxFps: false, maxBitrateMbps: true, fec: true });
  assert.deepEqual([...opt.QUALITY_FIELDS], ["codec", "maxFps", "maxBitrateMbps", "fec"]);
  assert.equal(opt.recommendationInUse(now, rec), false);
  assert.equal(opt.recommendationInUse({ ...rec, theme: "dark" }, rec), true);
  // "Öneriyi Uygula" writes all four (the preset alone did not touch the error correction)
  const card = read("src/lib/LinkTest.svelte");
  assert.match(card, /store\.update\(\{ codec: rec\.codec, maxFps: rec\.maxFps, maxBitrateMbps: rec\.maxBitrateMbps, fec: rec\.fec \}\)/);
  for (const k of ["ltNow", "recommended", "ltPresetAdjusted", "ltVerdictAdjusted", "ltApplyHint", "ltApplyOnSender", "ltWhy", "ltWhyVaries"]) {
    assert.ok(k in dict.en && k in dict.tr, k);
  }
});

test("Wi-Fi details: no call that needs Windows' location permission (24H2 would ask the user)", () => {
  // WlanQueryInterface's channel number (the band) is not one of them; these are, and DuoScreen calls none
  const gated = ["wlan_intf_opcode_current_connection", "WlanGetAvailableNetworkList", "WlanGetNetworkBssList", "WlanScan", "WlanRegisterNotification", "GetLanIdentifiers", "Geolocator"];
  const dirs = ["crates/duo-core/src", "crates/duo-engine/src", "crates/duo-media/src", "crates/duo-cli/src", "src-tauri/src"];
  let seen = 0;
  for (const d of dirs) {
    for (const f of readdirSync(new URL(`../${d}/`, import.meta.url))) {
      if (!f.endsWith(".rs")) continue;
      const code = read(`${d}/${f}`).split(/\r?\n/).filter((l) => !l.trim().startsWith("//")).join("\n");
      seen++;
      for (const g of gated) assert.ok(!code.includes(g), `${d}/${f} calls ${g}`);
    }
  }
  assert.ok(seen > 30, `${seen} files`);
  assert.match(read("crates/duo-engine/src/net.rs"), /wlan_intf_opcode_channel_number/);
});

test("no virtual screen driver: the card offers the driver's official page and Yansıt; with a driver nothing to do", () => {
  assert.match(dict.tr.vdNoneText, /yansıt/);
  const helper = read("src/lib/VirtualHelper.svelte");
  assert.match(helper, /call\("open_windows_settings", \{ page: "vdd" \}\)/);
  assert.match(helper, /displayMode: "mirror"/);
  // the page is the official releases page, fixed in the backend (the UI cannot open any other address)
  assert.match(read("src-tauri/src/lib.rs"), /"vdd" => Some\(VDD_RELEASES\)/);
  assert.match(read("src-tauri/src/lib.rs"), /github\.com\/VirtualDrivers\/Virtual-Display-Driver\/releases/);
  // the card only shows without a driver ("Genişlet" turns an existing virtual screen on by itself)
  assert.match(read("src/lib/SenderView.svelte"), /displayMode \?\? "auto"\) !== "mirror" && app\.virtualDisplay\?\.state === "none"/);
});

test("Ekran Boyutu: the choices keep the monitor's shape like the Rust side, and the lists agree", () => {
  const o = opt;
  // a 2880x1620 laptop: its own size, then the 16:9 sizes below it, largest first (not 2132x1200: no driver has it)
  assert.deepEqual(
    o.screenSizeChoices(2880, 1620, 0).map((c) => `${c.size}:${c.w}x${c.h}`),
    ["0:2880x1620", "1440:2560x1440", "1080:1920x1080", "900:1600x900", "720:1280x720"],
  );
  // 16:10 has 1920x1200; a 3:2 Surface its own shape
  assert.ok(o.screenSizeChoices(2560, 1600, 0).some((c) => c.w === 1920 && c.h === 1200));
  assert.deepEqual(o.screenSizeChoices(2736, 1824, 0).slice(1, 4).map((c) => `${c.w}x${c.h}`), ["2700x1800", "2160x1440", "1800x1200"]);
  // a 1080p monitor: only smaller sizes; 16:10 and portrait keep their shape
  assert.deepEqual(o.screenSizeChoices(1920, 1080, 0).map((c) => c.size), [0, 900, 720]);
  assert.deepEqual(o.sizedScreen(2560, 1600, 1200), { w: 1920, h: 1200 });
  assert.deepEqual(o.sizedScreen(1600, 2560, 1200), { w: 1200, h: 1920 });
  assert.equal(o.sizedScreen(1920, 1080, 1080), null, "not smaller: its own size");
  // a stored choice that fits no more (another monitor) is still shown
  assert.ok(o.screenSizeChoices(1920, 1080, 720).some((c) => c.size === 720));
  assert.ok(o.screenSizeChoices(3840, 2160, 720).some((c) => c.size === 720), "720 is below the four nearest on 4K, still listed when chosen");
  // the same list as duo-core's SCREEN_SIZES
  const rust = read("crates/duo-core/src/config.rs").match(/pub const SCREEN_SIZES: \[u32; \d+\] = \[([^\]]+)\]/)[1].split(",").map((x) => Number(x.trim()));
  assert.deepEqual([...o.SCREEN_SIZES], rust);
  // the picture goes to the chosen monitor, else the primary
  const mons = [{ id: "A", width: 1, height: 1, primary: false }, { id: "B", width: 2, height: 2, primary: true }];
  assert.equal(o.presentMonitorOf(mons, "").id, "B");
  assert.equal(o.presentMonitorOf(mons, "A").id, "A");
  assert.equal(o.presentMonitorOf(mons, "gone").id, "B");
});
