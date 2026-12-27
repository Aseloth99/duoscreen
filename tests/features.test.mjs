// Sound on the other computer, battery saving, presentation mode and the wired link: texts, defaults and contracts.
import test from "node:test";
import assert from "node:assert/strict";
import { lib, read } from "./load.mjs";

const { dict } = await lib("i18n");
const f = await lib("format");
const mock = await lib("mock");

test("the file transfer's cancel button says İptal (the family's word), Cancel in English", () => {
  assert.equal(dict.tr.cancel, "İptal");
  assert.equal(dict.en.cancel, "Cancel");
  assert.match(read("src/lib/FilesCard.svelte"), /tr\("cancel"\)/, "the same word as everywhere else");
});

test("Sesi Diğer Bilgisayarda Çal: off by default everywhere, and the hint says this PC's speakers keep playing", () => {
  assert.equal(dict.tr.audioToPeer, "Sesi Diğer Bilgisayarda Çal");
  assert.equal(dict.en.audioToPeer, "Play Sound on the Other Computer");
  assert.equal(mock.defaultSettings().audioToPeer, false);
  assert.match(read("crates/duo-core/src/config.rs"), /audio_to_peer: false,/);
  assert.match(dict.tr.audioToPeerHint, /kendi hoparlörleri de çalmaya devam eder/);
  assert.match(dict.tr.audioToPeerHint, /susturmak bu ayarın işi değildir/);
  assert.match(dict.en.audioToPeerHint, /own speakers keep playing/);
  // a sender's setting; both status cards show the sound while the session has it
  const settings = read("src/lib/SettingsView.svelte");
  assert.match(settings, /checked=\{st\.audioToPeer\}[^>]*onchange=\{\(audioToPeer\) => set\(\{ audioToPeer \}\)\}/);
  const card = read("src/lib/StatusCard.svelte");
  assert.match(card, /s\.audio && live/);
  assert.deepEqual([dict.tr.audioRow, dict.en.audioRow], ["Ses", "Sound"]);
});

test("Pilde Güç Tasarrufu: the card reads 'Pil Tasarrufu: 30 fps' with whose battery and why", () => {
  assert.equal(dict.tr.powerSaving, "Pil Tasarrufu");
  assert.equal(dict.tr.powerSavingLocalLow.replace("{fps}", "30"), "30 fps: bu bilgisayarın pili %30'un altında");
  assert.equal(dict.tr.powerSavingRemoteSaver.replace("{fps}", "30"), "30 fps: diğer bilgisayarda Windows pil tasarrufu açık");
  for (const l of ["tr", "en"]) {
    assert.match(dict[l].batterySaverHint, /30/);
    assert.match(dict[l].batterySaverHint, /40/);
  }
  // the reasons the engine sends ("low" / "saver") and an older receiver's plain "saving"
  const card = read("src/lib/StatusCard.svelte");
  for (const k of ["powerSavingLocalLow", "powerSavingRemoteLow", "powerSavingLocalSaver", "powerSavingRemoteSaver", "powerSavingLocal", "powerSavingRemote"]) {
    assert.match(card, new RegExp(`"${k}"`), k);
  }
  const s = mock.createMock("?mock=receiver-streaming&power=local&reason=saver");
  return s.call("get_state").then((st) => {
    assert.equal(st.session.powerFps, 30);
    assert.equal(st.session.powerReason, "saver");
  });
});

test("Kablolu bağlantı: 2,5 Gbit/sn in Turkish, 2.5 Gbit/s in English, the same as Rust's text", () => {
  assert.equal(f.gbitText(2500, "tr"), "2,5 Gbit/sn");
  assert.equal(f.gbitText(2500, "en"), "2.5 Gbit/s");
  assert.equal(f.gbitText(1000, "tr"), "1 Gbit/sn");
  assert.equal(f.gbitText(10_000, "en"), "10 Gbit/s");
  assert.equal(dict.tr.cableOn.replace("{speed}", f.gbitText(2500, "tr")), "Kablolu bağlantı (2,5 Gbit/sn)");
  assert.match(read("crates/duo-core/src/cable.rs"), /assert_eq!\(speed_text\(2500, true\), "2,5 Gbit\/sn"\)/);
  assert.match(read("src/lib/StatusCard.svelte"), /s\.cableMbps > 0 && live/);
});

test("Sunum Modu: off by default, never says it changes Windows, offers Windows' own page for Rahatsız Etme", () => {
  assert.equal(dict.tr.presentationMode, "Sunum Modu: Paylaşırken Bildirimleri Gizle");
  assert.equal(mock.defaultSettings().presentationMode, false);
  assert.match(read("crates/duo-core/src/config.rs"), /presentation_mode: false,/);
  assert.match(dict.tr.presentationModeHint, /Windows bildirimlerini kendisi kapatmaz/);
  assert.match(dict.tr.presentOpen, /Rahatsız Etme/);
  // the button opens ms-settings:quiethours; nothing in the code writes Focus Assist (WNF / CloudStore)
  assert.match(read("src-tauri/src/lib.rs"), /"quiet" => Some\("ms-settings:quiethours"\)/);
  assert.match(read("src/lib/StatusCard.svelte"), /open_windows_settings", \{ page: "quiet" \}/);
  for (const p of ["crates/duo-engine/src/presentation.rs", "crates/duo-engine/src/service.rs", "src-tauri/src/toast.rs", "src-tauri/src/lib.rs"]) {
    const code = read(p).split("\n").filter((l) => !l.trim().startsWith("//")).join("\n");
    assert.doesNotMatch(code, /NtUpdateWnfStateData|ZwUpdateWnfStateData|RtlPublishWnfStateData|CloudStore/, p);
  }
  // the state carries it with the names api.ts knows
  assert.match(read("src/lib/api.ts"), /presentation: Presentation;/);
  assert.match(read("crates/duo-engine/src/service.rs"), /"presentation": self\.0\.presentation/);
});
