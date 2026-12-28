import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, basename } from "node:path";
import { fileURLToPath } from "node:url";
import { lib, read, shared } from "./load.mjs";

const { dict, t, fill, isKey } = await lib("i18n");
const link = await lib("link");
const root = fileURLToPath(new URL("../", import.meta.url));

function files(dir, ext) {
  const out = [];
  for (const name of readdirSync(dir)) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) out.push(...files(p, ext));
    else if (ext.some((e) => name.endsWith(e))) out.push(p);
  }
  return out;
}

test("Turkish and English have exactly the same keys, none of them empty", () => {
  const en = Object.keys(dict.en).sort();
  const tr = Object.keys(dict.tr).sort();
  // named both ways, so the message says which language lacks what
  assert.deepEqual(en.filter((k) => !tr.includes(k)), [], "keys missing in Turkish");
  assert.deepEqual(tr.filter((k) => !en.includes(k)), [], "keys missing in English");
  assert.deepEqual(tr, en);
  for (const lang of ["en", "tr"]) {
    for (const [k, v] of Object.entries(dict[lang])) assert.ok(typeof v === "string" && v.trim() !== "", `${lang}.${k} is empty`);
  }
});

test("every placeholder of a text is in the other language too", () => {
  const vars = (s) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();
  for (const k of Object.keys(dict.en)) assert.deepEqual(vars(dict.tr[k]), vars(dict.en[k]), k);
});

test("the family's wording: Açılışta Başlat, never 'Windows ile'; themes Sistem / Koyu / Açık", () => {
  assert.equal(dict.tr.startAtLogin, "Açılışta Başlat");
  assert.equal(dict.en.startAtLogin, "Start at Login");
  for (const v of Object.values(dict.tr)) assert.doesNotMatch(v, /windows ile başlat/i);
  assert.deepEqual([dict.tr.themeSystem, dict.tr.themeDark, dict.tr.themeLight], ["Sistem", "Koyu", "Açık"]);
  assert.equal(dict.tr.langAuto, "Otomatik (Sistem)");
});

test("the update wording: Güncellemeleri Denetle, Güncelle, Daha Sonra, Şimdi Kur; the hints say what waits for what", () => {
  assert.equal(dict.tr.checkUpdates, "Güncellemeleri Denetle");
  assert.equal(dict.tr.updateNow, "Güncelle");
  assert.equal(dict.tr.updateLater, "Daha Sonra");
  assert.equal(dict.tr.updateInstallNow, "Şimdi Kur");
  assert.equal(dict.tr.secUpdates, "Güncellemeler");
  assert.deepEqual([dict.tr.autoCheck, dict.tr.autoInstall], ["Güncellemeleri Otomatik Denetle", "Güncellemeleri Otomatik Kur"]);
  // the deferral is explained where it happens
  assert.match(dict.tr.updateWaitSession, /paylaşımı bitince kurulur; açık oturum kesilmez/);
  assert.match(dict.en.updateWaitSession, /installs when the screen sharing ends/);
  assert.match(dict.tr.updateInstallNowHint, /oturumu bitirir/);
  assert.match(dict.tr.autoInstallHint, /ekran paylaşılmıyorken/);
  // the hint says when the app asks (what the request carries: app-kit's updater.rs)
  assert.match(dict.tr.autoCheckHint, /dört saatte bir/);
  assert.match(dict.en.autoCheckHint, /every four hours/);
  assert.match(shared("app-kit/src/updater.rs"), /format!\("\{base\}\?appName=\{\}&currentVersion=\{current\}", crate::app\(\)\.name\)/);
});

test("the design setting: Tasarım with Neumorfik / Cam, and the hint says what each looks like", () => {
  assert.deepEqual([dict.tr.design, dict.tr.designNeu, dict.tr.designGlass], ["Tasarım", "Neumorfik", "Cam"]);
  assert.deepEqual([dict.en.design, dict.en.designNeu, dict.en.designGlass], ["Design", "Neumorphic", "Glass"]);
  for (const w of ["Neumorfik", "Cam"]) assert.ok(dict.tr.designHint.includes(w), w);
  for (const w of ["Neumorphic", "Glass"]) assert.ok(dict.en.designHint.includes(w), w);
});

test("the two role cards say what the user asked for", () => {
  assert.equal(dict.tr.roleSender, "Bu Bilgisayar Ekranını Paylaşır");
  assert.equal(dict.tr.roleReceiver, "Bu Bilgisayar Ek Ekran Olur");
  assert.equal(dict.tr.codecSharp, "Keskin Yazı (HEVC 4:4:4)");
  assert.deepEqual([dict.tr.presetText, dict.tr.presetBalanced, dict.tr.presetMotion], ["Metin", "Dengeli", "Hareket"]);
});

// Control labels are in Title Case (every word capitalised; English keeps its short words small after the first).
const LABELS = [
  "roleSender", "roleReceiver", "pair", "connect", "forget", "pairByAddress", "startSharing", "stopSharing",
  "codesMatch", "cancel", "close", "reopenStream", "endSession", "settings", "back", "minimize",
  "secGeneral", "secDisplay", "secNetwork", "secAdvanced", "role", "roleSenderShort", "roleReceiverShort", "deviceName",
  "language", "theme", "themeSystem", "themeDark", "themeLight", "startAtLogin", "autoConnect", "captureMonitor",
  "monitorAuto", "resolutionCap", "noCap", "fpsCap", "bitrateCap", "codecMode", "codecAuto", "codecSharp",
  "presentMonitor", "presentAuto", "fec", "fecAuto", "fecOff", "fecLow", "fecMedium", "fecHigh", "port", "highPriority",
  "allowTearing", "softwareDecode", "linkQuality", "peersTitle", "trustedTitle", "showOn", "rtt", "jitter", "loss",
  "bitrate", "frameRate", "latency", "fecInUse", "recovered", "retransmits", "keyframes", "residualLoss",
  "connectedTo", "codec", "resolution", "encoder", "decoder", "duration", "address", "thisPcName", "fingerprint",
  "gpu", "encoders", "decoders", "secAbout", "pairingTitle", "addressTitle", "warnTitle", "errTitle", "welcomeTitle",
  "waitingTitle", "noPeersTitle", "forgetTitle", "design", "designNeu", "designGlass", "accent", "recommended",
  "virtualBadge", "primaryBadge", "pairedBadge", "newBadge", "busyBadge", "offlineBadge", "streamingBadge",
  "phaseIdle", "phaseSearching", "phaseConnecting", "phasePairing", "phaseStreamingSender", "phaseStreamingReceiver",
  "phasePaused", "phaseError", "gradeUnknown", "gradeExcellent", "gradeGood", "gradeFair", "gradePoor",
  "secUpdates", "checkUpdates", "autoCheck", "autoInstall", "updateNotes", "updateNow", "updateLater",
  "updateCancel", "updateRetry", "updateInstallNow", "updateMandatory",
  "vdTitleNone", "displayModeTitle", "modeExtend", "modeMirror", "mirrorMonitor", "installDriver", "netPublicTitle", "netOpen", "sharedScreen", "codecH264",
  "presetTitle", "presetText", "presetBalanced", "presetMotion", "presetCustom", "diagTitle", "diagButton",
  "allowInput", "remoteInput", "historyTitle", "historyClear", "historyAll", "historyLess",
  "batterySaver", "powerSaving", "adaptiveResolution", "hotkey", "wake", "clipboard", "clipboardRow",
  "netHide", "linkTestTitle", "linkTestRun", "linkTestAgain", "ltSpeed", "ltConnection", "ltApply", "ltNow", "wizTitle", "wizRole", "wizPair",
  "wizVirtual", "wizFirewall", "wizTest", "wizNext", "wizBack", "wizSkip", "wizFinish", "wizReopen", "wizOpen",
  "menuShow", "menuHide", "menuQuit", "menuFiles", "touchRow", "penRow", "fileTransfer", "filesRow", "filesTitle",
  "filesPick", "filesPickFolder", "filesOpenFolder", "resetSettings", "resetYes", "maximize", "menuSettings",
  "groupThisPc", "groupStart", "groupSession", "groupQuality", "groupConnection", "groupPerformance", "groupDevice", "groupUpdates", "groupReset",
  "audioToPeer", "audioRow", "cableRow", "presentationMode", "presentRow", "presentOpen",
  "codeTitle", "codeShow", "codeNew", "codeConnect", "codeRetry", "codeFailedTitle", "codeExpiredTitle", "pathRow",
];
const SMALL_EN = new Set(["a", "an", "the", "to", "of", "on", "in", "by", "at", "for", "and", "or"]);
// Turkish keeps the question particle and the short conjunctions small ("Unutulsun mu?").
const SMALL_TR = new Set(["mı", "mi", "mu", "mü", "ve", "ile", "da", "de"]);

function titleCase(text, lang) {
  const words = text.split(/\s+/).filter(Boolean);
  return words.every((w, i) => {
    const core = w.replace(/^[^\p{L}\d]+/u, "");
    if (!core || /^\d/.test(core)) return true;
    if (i > 0 && (lang === "en" ? SMALL_EN : SMALL_TR).has(core.toLowerCase().replace(/[?.!,]+$/, ""))) return true;
    const first = core[0];
    return first === first.toLocaleUpperCase(lang === "tr" ? "tr-TR" : "en-US");
  });
}

test("control labels are in Title Case in both languages", () => {
  for (const k of LABELS) {
    assert.ok(k in dict.en, `unknown label key ${k}`);
    assert.ok(titleCase(dict.en[k], "en"), `en.${k}: "${dict.en[k]}"`);
    assert.ok(titleCase(dict.tr[k], "tr"), `tr.${k}: "${dict.tr[k]}"`);
  }
});

test("Turkish addresses the user as 'siz' (no 'sen' imperative endings in the guidance texts)", () => {
  for (const k of [
    "noPeersHint", "addressHint", "firewallNote", "portInvalid", "warnWeak24", "welcomeHint",
    "checkFailed", "updateErrWrite", "updateErrNetwork", "updateTip",
    "extendNoDriver", "vdOptMirror", "netPublicText", "controlHint",
    "fileTransferHint", "filesDrop", "fileErrBusy", "fileErrTooBig",
  ]) {
    assert.match(dict.tr[k], /(in|ın|un|ün)\b|(iniz|ınız|unuz|ünüz)\b/, `${k}: ${dict.tr[k]}`);
  }
  assert.doesNotMatch(dict.tr.welcomeHint, /(^|\s)(seç|aç)([\s.,!]|$)/u, "imperative 'sen' forms");
});

test("t falls back to English and to the key; fill replaces placeholders; isKey knows the dictionary", () => {
  assert.equal(t("tr", "pair"), "Eşleştir");
  assert.equal(t("en", "pair"), "Pair");
  assert.equal(fill("{name} ile {x}", { name: "A" }), "A ile {x}");
  assert.equal(fill(dict.tr.portHint, { a: 39500, b: 39502 }).startsWith("39500–39502"), true);
  assert.equal(isKey("errCapture"), true);
  assert.equal(isKey("some raw backend text"), false);
  assert.equal(isKey("toString"), false, "inherited names are not keys");
});

test("the backend's keys (errors, codec notes, warnings) all have texts", () => {
  const backendKeys = [
    "errCapture", "errEncoder", "errDecoder", "errNetwork", "errPeerRejected", "errPeerBusy", "errNotPaired",
    "errHandshake", "errTimeout", "errPortInUse", "errUnknown", "errExtend",
    "sharpActive", "sharpPeerCannot", "sharpLocalCannot", "sharpOff", "sharpAuto", "sharpAutoFailed", "h264Chosen",
  ];
  for (const k of backendKeys) assert.equal(isKey(k), true, k);
  // and every codec note the Rust side declares is among them
  const notes = [...read("crates/duo-core/src/negotiate.rs").matchAll(/pub const NOTE_\w+: &str = "(\w+)"/g)].map((m) => m[1]);
  assert.ok(notes.length >= 7, `found ${notes.length} notes`);
  for (const n of notes) assert.ok(backendKeys.includes(n), `note ${n} has no text`);
});

test("the virtual screen card names the buttons it tells the user to press", () => {
  for (const lang of ["en", "tr"]) {
    assert.ok(dict[lang].vdOptDriver.includes(dict[lang].installDriver), `${lang}.vdOptDriver`);
    assert.ok(dict[lang].vdOptMirror.includes(dict[lang].modeMirror), `${lang}.vdOptMirror`);
    assert.ok(dict[lang].extendNoDriver.includes(dict[lang].modeMirror), `${lang}.extendNoDriver`);
    // no links in the texts: the button opens the driver's official page, the user installs it
    for (const k of ["vdNoneText", "vdOptDriver", "vdOptPlug", "vdOptMirror", "extendNoDriver"]) assert.doesNotMatch(dict[lang][k], /https?:|www\./, `${lang}.${k}`);
  }
  assert.match(dict.tr.extendScreen, /^Genişletilmiş ekran \(sanal, \{w\}×\{h\}\)$/);
  assert.match(dict.tr.mirroredScreen, /^Yansıtılan: \{name\}$/);
  assert.equal(dict.tr.modeExtend, "Genişlet");
  assert.equal(dict.tr.modeMirror, "Yansıt");
});

// ---------------------------------------------------------------- the whole UI, both directions

test("every text key the UI asks for exists in both languages", () => {
  const used = new Set();
  // (hues.ts: its keys are icon names; pagekeys.ts: keys of the keyboard)
  for (const f of files(join(root, "src"), [".svelte", ".ts"]).filter((f) => !["hues.ts", "pagekeys.ts"].includes(basename(f)))) {
    const src = readFileSync(f, "utf8");
    for (const m of src.matchAll(/\b(?:tr|trf|t\(\s*\w+(?:\.\w+)*\s*,)\s*\(?\s*"(\w+)"/g)) used.add(m[1]);
    for (const m of src.matchAll(/\bkey:\s*"(\w+)"/g)) used.add(m[1]);
  }
  assert.ok(used.size > 100, `found ${used.size} keys`);
  for (const k of used) {
    assert.ok(k in dict.en, `"${k}" is used but has no English text`);
    assert.ok(k in dict.tr, `"${k}" is used but has no Turkish text`);
  }
});

/** The text a .svelte file shows outside {expressions}: text nodes and the static user-facing attributes. */
function markupTexts(src) {
  const s = src
    .replace(/<script[\s\S]*?<\/script>/g, "")
    .replace(/<style[\s\S]*?<\/style>/g, "")
    .replace(/<!--[\s\S]*?-->/g, "");
  let out = "";
  let depth = 0;
  for (const ch of s) {
    if (ch === "{") depth++;
    else if (ch === "}") depth--;
    else if (depth === 0) out += ch;
  }
  const texts = [];
  for (const m of out.matchAll(/\b(placeholder|title|aria-label|aria-description|alt)="([^"]*)"/g)) texts.push(m[2]);
  for (const piece of out.replace(/<[^>]*>/g, "\n").split("\n")) if (piece.trim()) texts.push(piece.trim());
  return texts;
}

test("no hard-coded words in the components: every visible text comes from the dictionary", () => {
  // units and key names read the same in both languages
  const SAME = /\b(fps|Mbps|Hz|ms|Esc|F2|Shift)\b/g;
  for (const f of files(join(root, "src"), [".svelte"])) {
    for (const text of markupTexts(readFileSync(f, "utf8"))) {
      assert.doesNotMatch(text.replace(SAME, "").replace(/&\w+;/g, ""), /\p{L}/u, `${basename(f)}: "${text}"`);
    }
  }
  // the scanner itself sees text
  assert.deepEqual(markupTexts('<p class="x">Hello {a}</p><input placeholder="Type" />'), ["Type", "Hello"]);
});

/** Rust source without the unit tests (they sit at the end of each file) and without comments. */
function rustCode(file) {
  const src = readFileSync(file, "utf8");
  const cut = src.indexOf("#[cfg(test)]");
  const lines = (cut >= 0 ? src.slice(0, cut) : src).split(/\r?\n/);
  return lines.map((line) => {
    let inStr = false;
    for (let i = 0; i < line.length; i++) {
      const c = line[i];
      if (c === "\\" && inStr) i++;
      else if (c === '"') inStr = !inStr;
      else if (!inStr && c === "/" && line[i + 1] === "/") return line.slice(0, i);
    }
    return line;
  });
}
const rustFiles = () =>
  ["crates/duo-core/src", "crates/duo-engine/src", "crates/duo-media/src", "src-tauri/src"].flatMap((d) => files(join(root, d), [".rs"]));

test("the backend's keys (errors, codec notes, link warnings, pairing results) all have texts", () => {
  const keys = new Set();
  for (const f of rustFiles()) {
    for (const line of rustCode(f)) for (const m of line.matchAll(/"(err[A-Z]\w*)"/g)) keys.add(m[1]);
  }
  for (const m of read("crates/duo-core/src/negotiate.rs").matchAll(/NOTE_\w+: &str = "(\w+)"/g)) keys.add(m[1]);
  // what a session ended with (Son Oturumlar shows it): every key bye_key() can give
  const bye = [...read("crates/duo-engine/src/session.rs").matchAll(/=> \("(\w+)", (?:true|false)\)/g)].map((m) => m[1]);
  assert.ok(bye.includes("peerClosed") && bye.length >= 6, bye.join());
  for (const k of bye) keys.add(k);
  for (const k of ["errCapture", "errNetwork", "errAddress", "errPortInUse", "sharpActive", "sharpPeerCannot"]) assert.ok(keys.has(k), k);
  for (const k of keys) assert.equal(isKey(k), true, `the backend sends "${k}"`);
  const warnings = [...read("crates/duo-core/src/link.rs").matchAll(/LinkWarning::\w+ => "(\w+)"/g)].map((m) => m[1]).filter(Boolean);
  assert.ok(warnings.length >= 4);
  for (const w of warnings) assert.ok(link.warningKey(w), `link warning "${w}"`);
  const dialog = read("src/lib/PairingDialog.svelte");
  for (const r of ["done", "rejected", "timeout"]) assert.match(dialog, new RegExp(`\\b${r}: "result`), `pairing result "${r}"`);
});

test("Rust texts that reach the UI follow its language: no Turkish-only text outside t() / tf!()", () => {
  // the engine's error details, decoder name and GPU label, and the tray menu (see crates/duo-core/src/lang.rs).
  // Not shown in the app: the synthetic test picture, the crash file, the identity key file's errors (the app does
  // not start without it), the command-line tool's loopback run and its measurement tables, tests.
  const NOT_UI = ["synth.rs", "crashlog.rs", "keystore.rs", "loopback.rs", "stats.rs", "kit_tests.rs"];
  const TURKISH = /[çğıöşüÇĞİÖŞÜ]/;
  let checked = 0;
  for (const f of rustFiles()) {
    if (NOT_UI.includes(basename(f))) continue;
    const lines = rustCode(f);
    lines.forEach((line, i) => {
      for (const m of line.matchAll(/"((?:[^"\\]|\\.)*)"/g)) {
        if (!TURKISH.test(m[1])) continue;
        checked++;
        const prev = (lines[i - 1] ?? "").trimEnd();
        // t("tr", "en") / tf!("tr", "en"), split over lines too, or a ["tr", "en"] pair handed to t() later
        const ok = /(\bt|tf!)\(/.test(line) || /(\bt|tf!)\($/.test(prev) || /\[\s*"[^"]*",\s*"[^"]*"\s*\]/.test(line);
        assert.ok(ok, `${basename(f)}:${i + 1} ${m[0]} has no English twin`);
      }
    });
  }
  assert.ok(checked > 40, `checked ${checked} Turkish texts`);
});

test("a stream lowered for a bad link reads as asked: 1080p (bağlantı için düşürüldü), never below 1080p", () => {
  assert.equal(fill(dict.tr.resolutionReduced, { p: 1080 }), "1080p (bağlantı için düşürüldü)");
  assert.equal(fill(dict.en.resolutionReduced, { p: 1440 }), "1440p (lowered for the connection)");
  assert.equal(dict.tr.adaptiveResolution, "Bağlantı Kötüyse Çözünürlüğü Düşür");
  assert.match(dict.tr.adaptiveResolutionHint, /hiçbir zaman 1080p'nin altına inmez/);
  assert.match(dict.en.adaptiveResolutionHint, /never below 1080p/);
  assert.match(fill(dict.tr.resolutionReducedTip, { now: "1920×1080", full: "3840×2160" }), /^Şimdilik 1920×1080 gönderiliyor; tam boyut 3840×2160\./);
});

test("Kodla Bağlan: every cause the backend can name has a text in 'siz', and the hint for a blocking network is the asked one", () => {
  const keys = new Set();
  for (const f of ["crates/duo-core/src/rdv.rs", "crates/duo-engine/src/codelink.rs", "crates/duo-engine/src/service.rs"]) {
    for (const line of rustCode(join(root, f))) for (const m of line.matchAll(/"(codeHint[A-Z]\w*)"/g)) keys.add(m[1]);
  }
  for (const k of ["codeHintBlocked", "codeHintUdp", "codeHintSymmetric", "codeHintOneWay", "codeHintRelay", "codeHintNotFound", "codeHintSameRole", "codeHintFormat"]) {
    assert.ok(keys.has(k), `the backend names ${k}`);
  }
  for (const k of keys) {
    assert.ok(k in dict.tr && k in dict.en, `"${k}" has texts`);
    if (k !== "codeHintFormat") assert.match(dict.tr[k], /(in|ın|un|ün)\b|(iniz|ınız|unuz|ünüz)\b/, `${k}: ${dict.tr[k]}`);
  }
  assert.equal(
    dict.tr.codeHintBlocked,
    "Bu ağ cihazların birbirine bağlanmasını engelliyor (istemci yalıtımı / güvenlik duvarı). Telefonunuzun hotspot'unu ya da bir Ethernet kablosu kullanın.",
  );
  assert.equal(dict.tr.codeWhen, "Okul, yurt, kafe gibi cihazların birbirini görmediği ağlar için.");
  // the stages the request names, and the two paths
  assert.match(dict.tr.codeStagePublished, /^Kod yayınlandı…/);
  assert.match(dict.tr.codeStageFound, /^Karşı taraf bulundu/);
  assert.equal(dict.tr.codeStageTrying, "Bağlantı deneniyor…");
  assert.match(dict.tr.codeStageConnected, /^Bağlandı/);
  assert.equal(dict.tr.pathLan, "Yerel ağ");
  assert.equal(dict.tr.pathCodeDirect, "Kodla, doğrudan (NAT delme)");
  // the privacy line says where the code goes and that the picture never goes through a server
  for (const lang of ["tr", "en"]) assert.match(dict[lang].codePrivacy, /ntfy\.sh/);
  assert.match(dict.tr.codePrivacy, /hiçbir sunucudan geçmez/);
  // the path keys the backend gives (codelink.rs PathKind, Secured's default "lan") are the ones the UI reads
  const kinds = [...read("crates/duo-engine/src/codelink.rs").matchAll(/PathKind::\w+ => "(\w+)"/g)].map((m) => m[1]);
  assert.deepEqual(kinds.sort(), ["codeDirect", "codeLocal"]);
  const card = read("src/lib/StatusCard.svelte");
  for (const k of [...kinds, "lan"]) assert.match(card, new RegExp(`\\b${k}: "path`), k);
});
