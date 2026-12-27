import test from "node:test";
import assert from "node:assert/strict";
import { lib, read, shared } from "./load.mjs";

const u = await lib("updates");
const format = await lib("format");
const { dict, isKey } = await lib("i18n");
const mock = await lib("mock");

// ---------------------------------------------------------------- versions

test("version comparison, like updater.rs is_newer", () => {
  for (const [a, b] of [["1.0.1", "1.0.0"], ["1.0.10", "1.0.9"], ["1.1", "1.0.9"], ["2.0.0", "1.99.99"], ["v1.0.1", "1.0.0"], ["0.1.1", "0.1"]]) {
    assert.equal(u.isNewer(a, b), true, `${a} > ${b}`);
  }
  for (const [a, b] of [["1.0.0", "1.0.0"], ["1.0", "1.0.0"], ["1.0.0", "1.0.1"], ["abc", "1.0.0"], ["1.0.0-beta", "1.0.0"], ["9.9.9", ""]]) {
    assert.equal(u.isNewer(a, b), false, `${a} !> ${b}`);
  }
});

// ---------------------------------------------------------------- release notes

test("notes of several versions are split into one block per version, newest first as sent", () => {
  const raw = "1.0.3\n- üç\n\n1.0.2\n- iki\n- iki b\n\n1.0.1\n- bir";
  assert.deepEqual(u.splitNotes(raw, "1.0.0"), [
    { version: "1.0.3", text: "- üç" },
    { version: "1.0.2", text: "- iki\n- iki b" },
    { version: "1.0.1", text: "- bir" },
  ]);
});

test("versions this PC already has are left out of the notes", () => {
  const raw = "1.0.2\n- new\n\n1.0.1\n- older\n\n1.0.0\n- first";
  assert.deepEqual(u.splitNotes(raw, "1.0.1").map((n) => n.version), ["1.0.2"]);
  assert.deepEqual(u.splitNotes(raw, "1.0.2"), [], "nothing new to read");
});

test("a blank line inside one version's notes stays with that version; v prefixes, colons and CRLF are fine", () => {
  const raw = "v1.0.2:\r\n- first paragraph\r\n\r\nsecond paragraph of 1.0.2\r\n\r\n1.0.1\r\n- other";
  assert.deepEqual(u.splitNotes(raw, "1.0.0"), [
    { version: "1.0.2", text: "- first paragraph\n\nsecond paragraph of 1.0.2" },
    { version: "1.0.1", text: "- other" },
  ]);
});

test("notes without any version line are one block; nothing is nothing", () => {
  assert.deepEqual(u.splitNotes("  Düzeltmeler ve iyileştirmeler.\n\nİkinci paragraf. ", "1.0.0"), [
    { version: "", text: "Düzeltmeler ve iyileştirmeler.\n\nİkinci paragraf." },
  ]);
  assert.deepEqual(u.splitNotes("", "1.0.0"), []);
  assert.deepEqual(u.splitNotes(null, "1.0.0"), []);
});

test("HTML notes are turned into text, never kept as markup", () => {
  const t = u.notesToText("<p>Yeni <b>özellik</b></p><ul><li>a</li><li>b &amp; c</li></ul><script>alert(1)</script>");
  assert.doesNotMatch(t, /<|>/, t);
  assert.match(t, /Yeni özellik/);
  assert.equal(u.notesToText("x".repeat(30000)).length, 20000, "cut like the backend");
});

// ---------------------------------------------------------------- errors

test("every error code the backend reports has its own sentence in both languages", () => {
  const rust = shared("app-kit/src/updater.rs");
  const body = rust.slice(rust.indexOf("pub fn ui(&self)"), rust.indexOf("impl std::fmt::Display for UpdErr"));
  const codes = [...body.matchAll(/=> (?:"(\w+)"\.into\(\)|format!\("(\w+):)/g)].map((m) => m[1] ?? m[2]);
  assert.ok(codes.length >= 10, `found ${codes}`);
  for (const code of codes.filter((c) => c !== "cancelled")) {
    const { key } = u.errorKey(`${code}: detail`);
    assert.notEqual(key, "updateErrOther", `"${code}" has no own text`);
    assert.ok(isKey(key), key);
  }
  // and the command's own refusal
  assert.equal(u.errorKey("no_offer").key, "updateErrNoOffer");
});

test("a failure says what went wrong and that the installed version keeps working", () => {
  const tr = u.errorText("checksum", "tr");
  assert.match(tr, /SHA-256 uyuşmuyor/);
  assert.match(tr, /Kullandığınız sürüm çalışmaya devam ediyor/);
  assert.match(u.errorText("checksum", "en"), /SHA-256 mismatch.*keeps working/);
  assert.match(u.errorText("http: 503", "en"), /\(503\)/);
  assert.match(u.errorText("io: Access is denied. (os error 5)", "tr"), /yerine konamadı \(Access is denied\. \(os error 5\)\)/);
  assert.match(u.errorText("not_writable: denied", "tr"), /DuoScreen\.exe'yi yazılabilir bir klasöre/);
  assert.match(u.errorText("something new: x", "en"), /Unexpected error: x/);
  assert.match(u.errorText("weird", "en"), /Unexpected error: weird/);
});

// ---------------------------------------------------------------- progress

test("sizes, speed and the progress line", () => {
  assert.equal(format.size(800, "tr"), "800 B");
  assert.equal(format.size(512 * 1024, "tr"), "512 KB");
  assert.equal(format.size(10_916_352, "tr"), "10,4 MB");
  assert.equal(format.size(-1, "tr"), "—");
  assert.equal(format.rate(2.1 * 1024 * 1024, "en"), "2.1 MB/s");
  assert.equal(format.rate(2.1 * 1024 * 1024, "tr"), "2,1 MB/sn");
  assert.equal(u.percent(4_412_000, 10_916_352), 40);
  assert.equal(u.percent(5, 0), null, "size not known");
  assert.equal(u.percent(11, 10), 100);
  assert.equal(u.progressText(4_412_000, 10_916_352, 2.1 * 1024 * 1024, "tr"), "%40 · 4,2 MB / 10,4 MB · 2,1 MB/sn");
  assert.equal(u.progressText(4_412_000, 10_916_352, 0, "en"), "40% · 4.2 MB / 10.4 MB");
  assert.equal(u.progressText(3 * 1024 * 1024, 0, 0, "en"), "3.0 MB");
});

// ---------------------------------------------------------------- the title-bar indicator and the deferral

test("the indicator: nothing without an offer, 'Update · vX', and 'Update Waiting' while a session holds it back", () => {
  assert.equal(u.indicator(null), null);
  assert.equal(u.indicator(mock.updateState("none", false)), null);
  assert.equal(u.indicator(mock.updateState("updated", false)), null);
  assert.deepEqual(u.indicator(mock.updateState("offer", true)), { key: "menuUpdate", version: "1.1.2" });
  assert.deepEqual(u.indicator(mock.updateState("ready", false)), { key: "menuUpdate", version: "1.1.2" }, "waits for the window only");
  assert.deepEqual(u.indicator(mock.updateState("ready", true)), { key: "updatePendingPill", version: "1.1.2" });
  assert.deepEqual(u.indicator(mock.updateState("downloading", true)), { key: "updatePendingPill", version: "1.1.2" });
  assert.equal(dict.tr.updatePendingPill, "Güncelleme Bekliyor · v{v}");
  assert.equal(dict.tr.menuUpdate, "Güncelle · v{v}");
});

test("the tray row says exactly what the indicator says (Rust builds it: app-shell's tray.rs)", () => {
  const m = shared("app-shell/src/tray.rs").match(/tf!\("([^"]+)", "([^"]+)", v\)/);
  assert.ok(m, "first_rows in tray.rs");
  assert.equal(m[1].replace("{}", "{v}"), dict.tr.menuUpdate);
  assert.equal(m[2].replace("{}", "{v}"), dict.en.menuUpdate);
});

test("the update card: plain-text notes only, and Install Now only while a session holds the update back", () => {
  const card = read("src/lib/UpdateCard.svelte");
  assert.doesNotMatch(card.replace(/<!--[\s\S]*?-->/g, ""), /\{@html/, "server text never becomes markup");
  const held = card.indexOf("{:else if heldBySession}\n        <button");
  assert.ok(held > 0, "the held-back branch of the buttons");
  const installNow = card.indexOf('tr("updateInstallNow")');
  assert.ok(installNow > held && installNow < card.indexOf("{:else}", held), "Install Now sits in that branch alone");
  assert.equal(card.split('tr("updateInstallNow")').length, 2, "and nowhere else");
  assert.match(card, /heldBySession = \$derived\(st === "ready" && u\.waitingFor === "session"\)/);
});

test("the mock's update states are complete and say what the install waits for", () => {
  const ref = Object.keys(mock.updateState("offer", false)).sort();
  for (const scene of mock.UPDATE_SCENES) {
    for (const busy of [false, true]) {
      const s = mock.updateState(scene, busy);
      assert.deepEqual(Object.keys(s).sort(), ref, scene);
      assert.ok(["", "session", "window"].includes(s.waitingFor), scene);
      if (s.phase.state === "failed") assert.ok(isKey(u.errorKey(s.phase.error).key));
    }
  }
  assert.equal(mock.updateState("ready", true).waitingFor, "session");
  assert.equal(mock.updateState("ready", false).waitingFor, "window");
  assert.equal(mock.sessionBusy(mock.sceneState("sender-streaming", 0)), true);
  assert.equal(mock.sessionBusy(mock.sceneState("receiver-pairing", 0)), true);
  assert.equal(mock.sessionBusy(mock.sceneState("sender-idle", 0)), false);
  assert.equal(mock.sessionBusy(mock.sceneState("receiver-error", 0)), false);
});

test("the mock answers the update commands like the backend", async () => {
  const m = mock.createMock("?mock=sender-idle&update=offer");
  let s = await m.call("get_update");
  assert.equal(s.offer.version, "1.1.2");
  assert.equal(await m.call("check_update_now"), "offer:1.1.2");
  assert.equal(await m.call("install_update_now"), false, "nothing downloaded and waiting");
  assert.equal(await m.call("decline_update"), true);
  const none = mock.createMock("?mock=sender-idle");
  await assert.rejects(none.call("start_update"), /no_offer/);
  assert.equal(await none.call("check_update_now"), "up_to_date");
  const ready = mock.createMock("?mock=receiver-streaming&update=ready");
  s = await ready.call("get_update");
  assert.equal(s.waitingFor, "session");
  assert.equal(await ready.call("install_update_now"), true);
  assert.equal((await ready.call("get_update")).phase.state, "installing");
});
