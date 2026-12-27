import test from "node:test";
import assert from "node:assert/strict";
import { lib, read, shared } from "./load.mjs";

const files = await lib("files");
const format = await lib("format");
const mock = await lib("mock");
const backend = await lib("backend");
const { dict, isKey } = await lib("i18n");

/** Field names of a Rust struct (serde camelCase) and of a TypeScript interface. */
function rustFields(rel, name) {
  const m = read(rel).match(new RegExp(`pub struct ${name} \\{([\\s\\S]*?)\\n\\}`));
  assert.ok(m, `${rel}: struct ${name}`);
  return [...m[1].matchAll(/^\s*pub (\w+):/gm)].map((x) => x[1].replace(/_(\w)/g, (_, c) => c.toUpperCase())).sort();
}
function tsFields(name) {
  const m = read("src/lib/api.ts").match(new RegExp(`export interface ${name} \\{([\\s\\S]*?)\\n\\}`));
  assert.ok(m, `api.ts: interface ${name}`);
  return [...m[1].matchAll(/^ {2}(\w+)\??:/gm)].map((x) => x[1]).sort();
}

const outcome = (over = {}) => ({ incoming: true, ok: true, name: "rapor.pdf", items: 1, files: 1, bytes: 1_500_000, reason: "", at: 1, seq: 1, ...over });
const progress = (over = {}) => ({ incoming: false, name: "Tatil", items: 3, files: 148, doneFiles: 61, bytes: 512 * 1024 * 1024, total: 1024 * 1024 * 1024, rate: 48 * 1024 * 1024, preparing: false, ...over });

test("Dosya Aktarımı: the transfer and its outcome have the same fields in Rust, api.ts and the mock", () => {
  const status = "crates/duo-engine/src/status.rs";
  for (const name of ["FileTransfer", "FileProgress", "FileOutcome"]) assert.deepEqual(tsFields(name), rustFields(status, name), name);
  for (const kind of ["sending", "got", "failed"]) {
    const f = mock.sampleFiles(kind, "D:\\x", 1000);
    assert.deepEqual(Object.keys(f).sort(), tsFields("FileTransfer"), kind);
    if (f.active) assert.deepEqual(Object.keys(f.active).sort(), tsFields("FileProgress"));
    if (f.last) assert.deepEqual(Object.keys(f.last).sort(), tsFields("FileOutcome"));
  }
  assert.ok(read("crates/duo-engine/src/service.rs").includes('"files": self.0.status.files()'), "the state carries it");
});

test("every reason key the engine can give has a text in both languages", () => {
  const rust = ["crates/duo-engine/src/files.rs", "crates/duo-engine/src/service.rs", "crates/duo-core/src/files.rs"].map(read).join("\n");
  const keys = [...new Set([...rust.matchAll(/"(fileErr\w+)"/g)].map((m) => m[1]))];
  assert.ok(keys.length >= 15, `found ${keys.length}`);
  for (const k of keys) {
    assert.ok(isKey(k), k);
    assert.ok(dict.tr[k] && dict.en[k], k);
  }
});

test("outcomes read as asked: 3 dosya geldi, one name, or why it did not work", () => {
  assert.equal(files.outcomeTitle(outcome({ items: 3, files: 3 }), "tr"), "3 dosya geldi");
  assert.equal(files.outcomeTitle(outcome({ items: 3, files: 3 }), "en"), "3 files arrived");
  assert.equal(files.outcomeTitle(outcome(), "tr"), "rapor.pdf geldi");
  assert.equal(files.outcomeTitle(outcome({ name: "Proje", files: 12 }), "tr"), "Proje geldi", "a folder by its name");
  assert.equal(files.outcomeTitle(outcome({ incoming: false, items: 2, files: 5 }), "tr"), "5 dosya gönderildi");
  assert.equal(files.outcomeTitle(outcome({ incoming: false }), "en"), "rapor.pdf was sent");
  const bad = outcome({ ok: false, incoming: false, reason: "fileErrDisk" });
  assert.equal(files.outcomeTitle(bad, "tr"), "Dosyalar gönderilemedi");
  assert.equal(files.outcomeDetail(bad, "", "tr"), dict.tr.fileErrDisk);
  assert.equal(files.outcomeDetail(outcome({ ok: false, reason: "fileErrFromTheFuture" }), "", "en"), dict.en.fileErrUnknown);
  assert.equal(files.outcomeDetail(outcome(), "D:\\İndirilenler\\DuoScreen", "tr"), "1,4 MB · D:\\İndirilenler\\DuoScreen klasörüne kaydedildi");
  assert.equal(files.outcomeDetail(outcome({ incoming: false }), "D:\\x", "en"), "1.4 MB", "a send says no folder");
});

test("a transfer on its way: name, the rest, bytes, percent, files and speed", () => {
  assert.equal(files.progressTitle(progress(), "tr"), "Tatil gönderiliyor +2 öğe daha");
  assert.equal(files.progressTitle(progress({ incoming: true, items: 1 }), "en"), "Receiving Tatil");
  assert.equal(files.progressTitle(progress({ preparing: true, items: 1 }), "tr"), "Tatil hazırlanıyor…");
  assert.equal(files.progressDetail(progress(), "tr"), "512 MB / 1,00 GB · %50 · 148 dosyadan 61 tanesi · 48,0 MB/sn");
  assert.equal(files.progressDetail(progress(), "en"), "512 MB / 1.00 GB · 50% · 61 of 148 files · 48.0 MB/s");
  assert.equal(files.progressDetail(progress({ preparing: true }), "en"), "");
  assert.equal(files.progressPct(progress({ total: 0 })), 100, "an empty file is done");
  assert.equal(files.progressPct(progress({ bytes: 2, total: 1 })), 100);
});

test("sizes: B, KB, MB, GB", () => {
  assert.deepEqual([0, 820, 14_540, 3_565_158, 1_363_652_116, 21_474_836_480].map(format.fileSize), ["0 B", "820 B", "14.2 KB", "3.4 MB", "1.27 GB", "20.0 GB"]);
});

test("why files cannot go now: the setting, no session, the other computer", () => {
  const app = mock.sceneState("sender-streaming", 1);
  assert.equal(files.sendBlock(app), "");
  assert.equal(files.sendBlock({ ...app, session: { ...app.session, phase: "paused" } }), "", "a paused session still moves files");
  assert.equal(files.sendBlock({ ...app, session: { ...app.session, files: false } }), "filesPeerOff");
  assert.equal(files.sendBlock(mock.sceneState("sender-idle", 1)), "filesNoSession");
  assert.equal(files.sendBlock({ ...app, settings: { ...app.settings, fileTransfer: false } }), "filesSettingOff");
});

test("mock: a send runs ~3 s and ends well; without a session it is refused with the reason; İptal stops it", async () => {
  const m = mock.createMock("?mock=sender-streaming");
  let s = await m.call("send_files", { paths: ["C:\\x\\rapor.pdf", "C:\\x\\Proje"] });
  assert.equal(s.files.active.name, "rapor.pdf");
  assert.equal((await m.call("send_files", { paths: ["b.txt"] })).files.last.reason, "fileErrBusy");
  // (a busy computer runs timers late)
  for (let i = 0; i < 100 && s.files.active; i++) {
    await new Promise((r) => setTimeout(r, 100));
    s = await m.call("get_state");
  }
  assert.equal(s.files.active, null);
  assert.deepEqual([s.files.last.ok, s.files.last.items, s.files.last.incoming], [true, 2, false]);
  s = await m.call("pick_files", { folders: true });
  assert.equal(s.files.active.name, "Proje");
  s = await m.call("cancel_transfer");
  assert.deepEqual([s.files.active, s.files.last.reason], [null, "fileErrCancelled"]);
  const idle = mock.createMock("?mock=sender-idle");
  assert.equal((await idle.call("send_files", { paths: ["a.txt"] })).files.last.reason, "fileErrNoSession");
  assert.equal(await idle.call("open_received_folder"), null);
});

test("the setting: Dosya Aktarımı, on by default in Rust and in the mock; its hint says where files go", () => {
  assert.equal(mock.defaultSettings().fileTransfer, true);
  assert.match(read("crates/duo-core/src/config.rs"), /file_transfer: true,/);
  assert.equal(dict.tr.fileTransfer, "Dosya Aktarımı");
  assert.equal(dict.tr.filesDrop, "Dosyaları buraya bırakın, diğer bilgisayara gitsin");
  assert.equal(dict.tr.filesOpenFolder, "Klasörü Aç");
  for (const l of ["tr", "en"]) assert.match(dict[l].fileTransferHint, /DuoScreen/);
  assert.match(dict.tr.fileTransferHint, /asla kendiliğinden açılmaz/);
  assert.match(read("src/lib/SettingsView.svelte"), /checked=\{st\.fileTransfer\}[^>]*onchange=\{\(fileTransfer\) => set\(\{ fileTransfer \}\)\}/);
});

test("touch and pen rows: shown on both sides while the session has them", () => {
  const card = read("src/lib/StatusCard.svelte");
  assert.match(card, /s\.touch && s\.phase === "streaming"/);
  assert.match(card, /s\.pen && s\.phase === "streaming"/);
  assert.deepEqual([dict.tr.touchRow, dict.tr.penRow], ["Dokunmatik", "Kalem"]);
  assert.deepEqual([dict.en.touchRow, dict.en.penRow], ["Touch", "Pen"]);
});

test("the file notice: its own window, made only when needed, never focused, never opening a file", () => {
  const conf = JSON.parse(read("src-tauri/tauri.conf.json"));
  const toast = conf.app.windows.find((w) => w.label === "toast");
  assert.ok(toast, "declared");
  for (const [k, v] of Object.entries({ url: "toast", create: false, visible: false, decorations: false, transparent: true, skipTaskbar: true, alwaysOnTop: true, focus: false })) {
    assert.equal(toast[k], v, k);
  }
  const cap = JSON.parse(read("src-tauri/capabilities/default.json"));
  assert.ok(cap.windows.includes("toast"));
  const rust = read("src-tauri/src/toast.rs");
  const window = shared("app-shell/src/toast.rs");
  assert.equal(backend.TOAST_EVENT, "duo://toast");
  assert.match(window, /event\("toast"\)/);
  assert.match(window, /SW_SHOWNOACTIVATE/);
  const lib = read("src-tauri/src/lib.rs");
  assert.match(lib, /if cfg\.label == app_shell::toast::TOAST_LABEL \{\s*continue;/, "not made at start-up");
  // "Klasörü Aç" opens the folder, nothing else: no command opens a received file
  assert.doesNotMatch(lib + rust, /open_received_file|ShellExecute/);
  const page = read("src/routes/toast/+page.svelte");
  assert.match(page, /call<null>\("open_received_folder"\)/);
  assert.match(page, /"toast_hide"/);
});
