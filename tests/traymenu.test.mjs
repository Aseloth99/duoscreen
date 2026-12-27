import test from "node:test";
import assert from "node:assert/strict";
import { lib, read, shared } from "./load.mjs";

const { menuRows, menuStateFrom, HOTKEY } = await lib("traymenu");
const { dict, t, fill } = await lib("i18n");
const backend = await lib("backend");
const mock = await lib("mock");

/** A menu state with everything at its everyday value; `over` changes what a test is about. */
const state = (over = {}) => ({
  displayMode: "",
  windowVisible: true,
  role: "sender",
  sharing: false,
  streamHidden: false,
  hotkey: true,
  files: false,
  offer: null,
  theme: "system",
  style: "neumorphic",
  accent: "teal",
  lang: "tr",
  ...over,
});

/** The rows in a short form: "--" for a separator, the id with "(off)" when disabled and "+keys" with the shortcut. */
const ids = (rows) => rows.map((r) => (r.kind === "sep" ? "--" : `${r.id}${r.disabled ? "(off)" : ""}${r.keys ? "+keys" : ""}`));
const labels = (rows, lang = "tr") =>
  rows.filter((r) => r.kind === "item").map((r) => (r.version ? fill(t(lang, r.key), { v: r.version }) : t(lang, r.key)));

test("sender: Gizle / Göster with the window, Ayarlar, then the sharing entry with its shortcut, Tema, Çıkış", () => {
  const open = menuRows(state(), false);
  assert.deepEqual(ids(open), ["hide", "settings", "--", "share+keys", "--", "theme", "--", "quit"]);
  assert.deepEqual(labels(open), ["Gizle", "Ayarlar", "Paylaşımı Başlat", "Tema", "Çıkış"]);
  assert.equal(open.find((r) => r.id === "share").keys, "Ctrl+Alt+D");
  assert.equal(HOTKEY, "Ctrl+Alt+D");
  const hidden = menuRows(state({ windowVisible: false }), false);
  assert.deepEqual(labels(hidden).slice(0, 1), ["Göster"]);
  assert.equal(hidden[0].id, "show");
});

test("sender: the entry follows the session (Başlat / Durdur), the shortcut only when Windows gave it", () => {
  const sharing = menuRows(state({ sharing: true }), false);
  assert.deepEqual(labels(sharing).slice(0, 3), ["Gizle", "Ayarlar", "Paylaşımı Durdur"]);
  assert.equal(sharing.find((r) => r.id === "share").icon, "stop");
  const noKey = menuRows(state({ hotkey: false }), false);
  assert.deepEqual(ids(noKey), ["hide", "settings", "--", "share", "--", "theme", "--", "quit"]);
  assert.deepEqual(labels(menuRows(state({ sharing: true }), false), "en").slice(0, 3), ["Hide", "Settings", "Stop Sharing"]);
});

test("receiver: Görüntüyü Yeniden Aç is always there, usable only once the picture was closed with Esc", () => {
  const showing = menuRows(state({ role: "receiver" }), false);
  assert.deepEqual(ids(showing), ["hide", "settings", "--", "stream(off)+keys", "--", "theme", "--", "quit"]);
  assert.deepEqual(labels(showing), ["Gizle", "Ayarlar", "Görüntüyü Yeniden Aç", "Tema", "Çıkış"]);
  const closed = menuRows(state({ role: "receiver", streamHidden: true, windowVisible: false }), false);
  assert.deepEqual(ids(closed), ["show", "settings", "--", "stream+keys", "--", "theme", "--", "quit"]);
});

test("no role picked yet: no session entry", () => {
  assert.deepEqual(ids(menuRows(state({ role: "none" }), false)), ["hide", "theme", "--", "quit"]);
});

test("an update on offer comes first, highlighted and with its own separator", () => {
  const rows = menuRows(state({ offer: "1.2.0" }), false);
  assert.deepEqual(ids(rows), ["update", "--", "hide", "settings", "--", "share+keys", "--", "theme", "--", "quit"]);
  assert.equal(labels(rows)[0], "Güncelle · v1.2.0");
  assert.equal(labels(rows, "en")[0], "Update · v1.2.0");
  assert.equal(rows[0].strong, true);
});

test("Tema opens in place with Sistem, Koyu, Açık; the one in use is checked", () => {
  const closed = menuRows(state({ theme: "dark" }), false);
  assert.equal(closed.find((r) => r.id === "theme").expanded, false);
  const open = menuRows(state({ theme: "dark" }), true);
  assert.deepEqual(ids(open), ["hide", "settings", "--", "share+keys", "--", "theme", "theme:system", "theme:dark", "theme:light", "--", "quit"]);
  assert.deepEqual(labels(open).slice(4, 7), ["Sistem", "Koyu", "Açık"]);
  assert.deepEqual(open.filter((r) => r.sub).map((r) => r.check), [false, true, false]);
  assert.equal(open.find((r) => r.id === "theme").expanded, true);
  assert.ok(open.filter((r) => r.sub).every((r) => r.tone === undefined), "the theme rows stay neutral");
});

test("Çıkış is the red entry at the bottom; every icon exists", () => {
  const rows = menuRows(state({ offer: "1.2.0" }), true);
  const quit = rows.at(-1);
  assert.equal(quit.id, "quit");
  assert.equal(quit.danger, true);
  const icon = read("src/lib/Icon.svelte");
  for (const r of rows) if (r.kind === "item") assert.match(icon, new RegExp(`\\b${r.icon}: '`), `icon ${r.icon}`);
  for (const r of menuRows(state({ role: "receiver" }), false)) if (r.kind === "item") assert.match(icon, new RegExp(`\\b${r.icon}: '`), r.icon);
  assert.match(icon, /\bnext: '/, "the theme row's arrow");
});

test("the page and the native fallback (tray.rs) say the same words in both languages", () => {
  // (Göster, Gizle, Tema and "Güncelle · vX" are the shared package's)
  const rust = read("src-tauri/src/tray.rs") + shared("app-shell/src/tray.rs");
  for (const k of ["menuShow", "menuHide", "menuSettings", "startSharing", "stopSharing", "reopenStream", "menuToMirror", "menuToExtend", "theme", "themeSystem", "themeDark", "themeLight", "menuQuit"]) {
    assert.ok(rust.includes(`t("${dict.tr[k]}", "${dict.en[k]}")`), `tray.rs has t("${dict.tr[k]}", "${dict.en[k]}")`);
  }
  assert.ok(rust.includes('tf!("Güncelle · v{}", "Update · v{}"'), "the update entry");
  assert.equal(dict.tr.menuUpdate, "Güncelle · v{v}");
  assert.ok(rust.includes(`pub const HOTKEY: &str = "${HOTKEY}";`));
});

test("Dosya Gönder… is there while the running session moves files, before Tema (like tray.rs rows)", () => {
  assert.deepEqual(ids(menuRows(state({ files: true, sharing: true }), false)), ["hide", "settings", "--", "share+keys", "files", "--", "theme", "--", "quit"]);
  assert.deepEqual(ids(menuRows(state({ role: "receiver", files: true }), false)), ["hide", "settings", "--", "stream(off)+keys", "files", "--", "theme", "--", "quit"]);
  assert.ok(!ids(menuRows(state(), false)).includes("files"));
  const row = menuRows(state({ files: true }), false).find((r) => r.id === "files");
  assert.deepEqual([t("tr", row.key), t("en", row.key)], ["Dosya Gönder…", "Send Files…"]);
  // the same rule as tray.rs: the session moves files, streaming or paused, any role
  const app = (phase, files) => ({ settings: { role: "receiver", theme: "dark", style: "glass", accent: "teal", lang: "tr" }, session: { phase, peerId: "", error: "", streamHidden: true, files }, hotkeyActive: true });
  assert.equal(menuStateFrom(app("paused", true), true, null).files, true);
  assert.equal(menuStateFrom(app("streaming", false), true, null).files, false);
  assert.equal(menuStateFrom(app("connecting", true), true, null).files, false);
  const rust = read("src-tauri/src/tray.rs");
  assert.match(rust, /Some\("streaming"\) \| Some\("paused"\)/);
  assert.match(rust, /Row::item\("files", t\("Dosya Gönder…", "Send Files…"\)\)/);
});

test("the menu's state is built like the backend builds it (tray.rs menu_state)", () => {
  const app = (role, session, extra = {}) => ({
    settings: { role, theme: "light", style: "glass", accent: "rose", lang: "en" },
    session: { phase: "idle", peerId: "", error: "", streamHidden: false, ...session },
    hotkeyActive: true,
    ...extra,
  });
  assert.deepEqual(menuStateFrom(app("sender", { phase: "streaming" }), true, null), state({
    sharing: true, theme: "light", style: "glass", accent: "rose", lang: "en",
  }));
  // searching for the paired receiver counts as sharing (the window's big button says "Durdur" then too)
  assert.equal(menuStateFrom(app("sender", { phase: "searching" }), true, null).sharing, true);
  assert.equal(menuStateFrom(app("sender", { phase: "idle" }), true, null).sharing, false);
  assert.equal(menuStateFrom(app("receiver", { phase: "streaming" }), true, null).sharing, false, "a receiver never shares");
  assert.equal(menuStateFrom(app("receiver", { phase: "paused", streamHidden: true }), true, null).streamHidden, true);
  assert.equal(menuStateFrom(app("sender", { streamHidden: true }), true, null).streamHidden, false);
  assert.equal(menuStateFrom(app("none", {}), false, "").offer, null, "an empty version is no offer");
  assert.equal(menuStateFrom(app("none", {}), false, "1.2.0").offer, "1.2.0");
  assert.equal(menuStateFrom(app("none", {}, { hotkeyActive: false }), false, null).hotkey, false);
  assert.equal(menuStateFrom({ ...app("sender", {}), settings: { role: "sender", theme: "dark", style: "paper", lang: "tr" } }, true, null).style, "neumorphic");
});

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

test("the menu state has the same fields in Rust, api.ts, traymenu.ts and the mock", async () => {
  const fields = rustFields("src-tauri/src/tray.rs", "MenuState");
  assert.deepEqual(tsFields("TrayMenuState"), fields);
  assert.deepEqual(Object.keys(state()).sort(), fields);
  const m = mock.createMock("?mock=receiver-hidden&theme=dark&window=hidden&update=offer");
  const s = await m.call("tray_menu_state");
  assert.deepEqual(Object.keys(s).sort(), fields);
  assert.equal(s.role, "receiver");
  assert.equal(s.streamHidden, true);
  assert.equal(s.windowVisible, false);
  assert.equal(s.theme, "dark");
  assert.ok(s.offer, "the mock's offer reaches the menu");
  assert.equal((await mock.createMock("?mock=sender-streaming").call("tray_menu_state")).sharing, true);
});

test("the menu's events are the ones app-shell's tray.rs sends", () => {
  const rust = shared("app-shell/src/tray.rs");
  assert.deepEqual([backend.MENU_STATE_EVENT, backend.MENU_SHOWN_EVENT], ["duo://menu-state", "duo://menu-shown"]);
  for (const name of ["menu-state", "menu-shown"]) assert.ok(rust.includes(`event("${name}")`), name);
  for (const e of [backend.MENU_STATE_EVENT, backend.MENU_SHOWN_EVENT]) assert.ok(read("src/lib/api.ts").includes(`"${e}"`), `api.ts documents ${e}`);
  assert.ok(rust.includes('pub const MENU_LABEL: &str = "traymenu";'));
});

test("the menu window: transparent, frameless, off the taskbar, on top, hidden until a right click", () => {
  const conf = JSON.parse(read("src-tauri/tauri.conf.json"));
  const [main, menu] = ["main", "traymenu"].map((l) => conf.app.windows.find((w) => w.label === l));
  assert.ok(menu, "the traymenu window is declared");
  assert.equal(menu.url, "menu");
  for (const [k, v] of Object.entries({ create: false, visible: false, decorations: false, transparent: true, shadow: false, resizable: false, skipTaskbar: true, alwaysOnTop: true, focus: false })) {
    assert.equal(menu[k], v, k);
  }
  // one WebView2 environment for the app: a window with other browser arguments would fail to be created
  assert.equal(menu.additionalBrowserArgs, main.additionalBrowserArgs);
  const cap = JSON.parse(read("src-tauri/capabilities/default.json"));
  assert.ok(cap.windows.includes("traymenu"), "the menu may call the app's commands and hear its events");
});

test("the card's transparent frame is the same size in the page, its CSS and tray.rs", () => {
  const page = read("src/routes/menu/+page.svelte");
  assert.match(page, /const PAD = 12;/);
  assert.match(page, /margin: 12px; \/\* PAD \*\//);
  assert.match(shared("app-shell/src/tray.rs"), /const MENU_PAD: f64 = 12\.0;/);
});

test("a hidden menu costs nothing: its web view stops drawing whenever it is hidden, and starts before it is shown", () => {
  const rust = shared("app-shell/src/tray.rs");
  const body = (name) => {
    const i = rust.search(new RegExp(`fn ${name}[<(]`));
    assert.ok(i >= 0, name);
    return rust.slice(i, rust.indexOf("\n}\n", i));
  };
  assert.match(body("setup_menu_window"), /set_webview_visible\(window, false\)/, "created hidden: nothing drawn");
  assert.match(body("hide_menu"), /w\.hide\(\);\s*set_webview_visible\(&w, false\)/);
  const show = body("show_menu");
  assert.ok(show.indexOf("set_webview_visible(&w, true)") < show.indexOf("w.show()"), "drawing starts before the window appears");
  // waking it up on the pointer's arrival only gives the memory back, it never starts the drawing of a hidden window
  assert.doesNotMatch(body("warm_up"), /set_webview_visible/);
  assert.doesNotMatch(body("tick"), /set_webview_visible\([^)]*true/);
});

test("the menu page stands alone: it never loads the main window's store", () => {
  const page = read("src/routes/menu/+page.svelte");
  assert.doesNotMatch(page, /store\.svelte|#lib\/tr\.ts/);
  assert.ok(page.indexOf('import "../../app.css"') < page.indexOf('import "../../glass.css"'));
  assert.match(page, /applyLook\(document\.documentElement, theme, resolveDesign\(ms\?\.style\), resolveAccent\(ms\?\.accent\)\)/);
});

test("Genişlet / Yansıt: a sender with a virtual display driver switches in one click, right under the sharing entry", () => {
  assert.deepEqual(ids(menuRows(state({ displayMode: "extend", sharing: true }), false)), ["hide", "settings", "--", "share+keys", "mode", "--", "theme", "--", "quit"]);
  const to = (mode) => menuRows(state({ displayMode: mode }), false).find((r) => r.id === "mode");
  assert.deepEqual([t("tr", to("extend").key), t("en", to("extend").key)], ["Ana Ekranı Yansıt", "Mirror the Main Screen"]);
  assert.deepEqual([t("tr", to("mirror").key), t("en", to("mirror").key)], ["Ekranı Genişlet", "Extend the Screen"]);
  // no driver (only mirroring is possible), or a receiver: no entry
  assert.ok(!ids(menuRows(state(), false)).includes("mode"));
  assert.ok(!ids(menuRows(state({ role: "receiver", displayMode: "extend" }), false)).includes("mode"));
  // built like tray.rs menu_state: only a sender, only with a driver ("on" or "off"), the effective mode
  const app = (role, vd, mode) => ({ settings: { role, theme: "dark", style: "glass", lang: "tr" }, session: { phase: "idle", peerId: "", error: "", streamHidden: false }, hotkeyActive: true, virtualDisplay: { state: vd }, displayMode: mode });
  assert.equal(menuStateFrom(app("sender", "off", "extend"), true, null).displayMode, "extend");
  assert.equal(menuStateFrom(app("sender", "on", "mirror"), true, null).displayMode, "mirror");
  assert.equal(menuStateFrom(app("sender", "none", "mirror"), true, null).displayMode, "");
  assert.equal(menuStateFrom(app("receiver", "on", "extend"), true, null).displayMode, "");
  const rust = read("src-tauri/src/tray.rs");
  assert.match(rust, /if ms\.display_mode == "extend" \{ t\("Ana Ekranı Yansıt", "Mirror the Main Screen"\) \}/);
  assert.match(rust, /Some\("on"\) \| Some\("off"\)/);
});
