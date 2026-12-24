import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync, existsSync, statSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { lib, read, shared } from "./load.mjs";

const backend = await lib("backend");
const mock = await lib("mock");
const { isKey } = await lib("i18n");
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

test("backend.ts knows exactly the commands listed in the api.ts contract", () => {
  const api = read("src/lib/api.ts");
  // The "Commands" block of the header comment: every `name(` before the "->" of a line.
  const block = api.slice(api.indexOf("Commands"), api.indexOf("Events:"));
  const listed = block
    .split(/\r?\n/)
    .map((line) => line.split("->")[0])
    .flatMap((line) => [...line.matchAll(/(\w+)\(/g)].map((m) => m[1]));
  assert.ok(listed.length >= 15, `parsed ${listed.length} commands from api.ts`);
  assert.deepEqual([...backend.COMMANDS].sort(), [...new Set(listed)].sort());
  assert.equal(backend.STATE_EVENT, "duo://state");
  assert.match(api, /"duo:\/\/state"/);
});

test("every command the UI sends is a known command", () => {
  const known = new Set(backend.COMMANDS);
  for (const f of files(join(root, "src"), [".svelte", ".ts"])) {
    const src = readFileSync(f, "utf8");
    for (const m of src.matchAll(/(?:store\.run|store\.win|call(?:<[^>]*>)?)\(\s*"(\w+)"/g)) assert.ok(known.has(m[1]), `${f}: ${m[1]}`);
  }
});

test("the mock is DEV-only: imported dynamically behind import.meta.env.DEV and nowhere else", () => {
  const src = read("src/lib/backend.ts");
  assert.match(src, /else if \(import\.meta\.env\.DEV\) \{\s*chosen = import\("\.\/mock"\)/);
  assert.doesNotMatch(src, /^import .*mock/m, "no static import of the mock");
  for (const f of files(join(root, "src"), [".svelte", ".ts"])) {
    if (f.endsWith("mock.ts") || f.endsWith("backend.ts")) continue;
    assert.doesNotMatch(readFileSync(f, "utf8"), /from ["'][^"']*mock["']|import\(["'][^"']*mock["']\)/, f);
  }
});

test("a production build (if one exists) carries no mock data", () => {
  const dir = join(root, "build");
  if (!existsSync(dir)) return;
  for (const f of files(dir, [".js", ".html"])) {
    const s = readFileSync(f, "utf8");
    assert.doesNotMatch(s, /Salon-Laptop|sceneState|receiver-streaming/, f);
  }
});

test("every mock scene is a complete AppState with keys the UI can translate", () => {
  const ref = mock.sceneState("sender-streaming", 1_000_000);
  const shape = (o) => Object.keys(o).sort();
  for (const scene of mock.SCENES) {
    const s = mock.sceneState(scene, 1_000_000);
    assert.deepEqual(shape(s), shape(ref), scene);
    assert.deepEqual(shape(s.settings), shape(ref.settings), scene);
    assert.deepEqual(shape(s.session), shape(ref.session), scene);
    assert.deepEqual(shape(s.link), shape(ref.link), scene);
    assert.deepEqual(shape(s.pairing), shape(ref.pairing), scene);
    for (const k of [s.session.error, s.session.codecNote].filter(Boolean)) assert.ok(isKey(k), `${scene}: ${k}`);
    assert.equal(s.firstRun, scene === "welcome");
  }
});

test("mock: a virtual screen that is off or missing, and turning it on in Windows' display settings", async () => {
  const s = mock.sceneState("sender-streaming", 1_000_000);
  assert.equal(s.virtualDisplay.state, "on");
  mock.virtualOff(s, "off");
  assert.equal(s.virtualDisplay.state, "off");
  assert.ok(s.virtualDisplay.driver, "the installed driver is named");
  assert.ok(!s.monitors.some((m) => m.virtual), "no virtual monitor while it is off");
  const n = mock.sceneState("sender-idle", 1_000_000);
  mock.virtualOff(n, "none");
  assert.deepEqual([n.virtualDisplay.state, n.virtualDisplay.driver], ["none", ""]);
  // ?vd=off: "Ekran Ayarlarını Aç" turns it on a moment later, like Windows would
  const b = mock.createMock("?mock=sender-idle&vd=off");
  assert.equal((await b.call("get_state")).virtualDisplay.state, "off");
  await b.call("open_windows_settings", { page: "display" });
  await new Promise((r) => setTimeout(r, 2700));
  const after = await b.call("get_state");
  assert.equal(after.virtualDisplay.state, "on");
  assert.ok(after.monitors.some((m) => m.virtual), "the virtual monitor appears");
  // ?net=public: a public network is reported
  const p = await mock.createMock("?mock=sender-idle&net=public").call("get_state");
  assert.ok(p.networks.some((x) => x.category === "public"));
});

test("Genişlet / Yansıt: the mode a session uses, the extended screen's size and adding the receiver's resolution", async () => {
  const m = mock.createMock("?mock=sender-streaming");
  let s = await m.call("get_state");
  assert.equal(s.settings.displayMode, "auto");
  assert.equal(s.displayMode, "extend", "a driver is there: auto extends");
  assert.ok(s.session.sourceVirtual && s.session.sourceWidth > 0);
  assert.equal(s.extend.exact, false);
  s = await m.call("add_virtual_mode");
  assert.deepEqual([s.extend.width, s.extend.height, s.extend.exact], [2880, 1620, true]);
  assert.equal(s.session.sourceWidth, 2880);
  s = await m.call("save_settings", { settings: { displayMode: "mirror" } });
  assert.equal(s.displayMode, "mirror");
  // no driver: auto mirrors
  const n = mock.sceneState("sender-streaming", 1_000_000);
  mock.virtualOff(n, "none");
  assert.equal(n.displayMode, "mirror");
  assert.equal(n.session.sourceVirtual, false);
});

test("mock: Recent Sessions are listed newest first and can be cleared", async () => {
  const m = mock.createMock("?mock=sender-idle");
  const h = await m.call("session_history");
  assert.ok(h.length >= 3);
  assert.ok(h.every((r, i) => i === 0 || h[i - 1].started > r.started), "newest first");
  for (const r of h) {
    assert.deepEqual(Object.keys(r).sort(), tsFields("SessionRecord"));
    if (r.end) assert.ok(isKey(r.end), r.end);
  }
  assert.deepEqual(await m.call("clear_session_history"), []);
  assert.deepEqual(await m.call("session_history"), []);
  assert.deepEqual(tsFields("SessionRecord"), rustFields("crates/duo-engine/src/history.rs", "SessionRecord"));
});

test("mock: Wake answers like the backend (a count, or an error without a known network card)", async () => {
  const m = mock.createMock("?mock=sender-idle");
  const s = await m.call("get_state");
  const can = s.trusted.find((t) => t.canWake);
  const cannot = s.trusted.find((t) => !t.canWake);
  assert.ok(can && cannot, "the idle scene has both kinds");
  assert.ok((await m.call("wake_device", { id: can.id })) > 0);
  await assert.rejects(m.call("wake_device", { id: cannot.id }));
  assert.deepEqual(tsFields("TrustedDevice").sort(), ["canWake", "id", "lastAddr", "name", "pairedAt"]);
});

test("mock defaults match the contract's documented defaults", () => {
  const d = mock.defaultSettings();
  assert.equal(d.maxFps, 60);
  assert.equal(d.maxBitrateMbps, 40);
  assert.equal(d.basePort, 39500);
  assert.equal(d.codec, "auto");
  assert.equal(d.fec, "auto");
  assert.equal(d.highPriority, true);
  assert.equal(d.allowTearing, false);
  assert.equal(d.softwareDecode, false);
  assert.equal(d.autoConnect, true);
  assert.equal(d.autoCheckUpdates, true);
  assert.equal(d.autoInstallUpdates, true);
});

test("the mock answers commands like the backend: role, pairing, forgetting", async () => {
  const m = mock.createMock("?mock=sender-idle");
  let s = await m.call("get_state");
  assert.equal(s.settings.role, "sender");
  s = await m.call("pair_device", { id: s.peers.find((p) => !p.paired).id });
  assert.equal(s.pairing.active, true);
  assert.match(s.pairing.code, /^\d{3} \d{3}$/);
  s = await m.call("confirm_pairing", { accept: false });
  assert.equal(s.pairing.active, false);
  assert.equal(s.pairing.result, "rejected");
  const id = s.trusted[0].id;
  s = await m.call("forget_device", { id });
  assert.equal(s.trusted.some((t) => t.id === id), false);
  s = await m.call("set_role", { role: "receiver" });
  assert.equal(s.settings.role, "receiver");
  assert.equal(await m.call("window_hide"), null);
});

test("mock data is made up (no real user names, paths or the developer's machine)", () => {
  const src = read("src/lib/mock.ts");
  assert.doesNotMatch(src, /C:\\\\Users|\bMSI\b|AppData/);
});

/** Field names of a Rust struct (serde camelCase) and of a TypeScript interface. */
function rustFields(rel, name, text = read(rel)) {
  const m = text.match(new RegExp(`pub struct ${name} \\{([\\s\\S]*?)\\n\\}`));
  assert.ok(m, `${rel}: struct ${name}`);
  // a #[serde(skip)] field never reaches the page
  return [...m[1].matchAll(/^\s*(#\[serde\(skip\)\]\s*)?pub (\w+):/gm)]
    .filter((x) => !x[1])
    .map((x) => x[2].replace(/_(\w)/g, (_, c) => c.toUpperCase()))
    .sort();
}
function tsFields(name) {
  const m = read("src/lib/api.ts").match(new RegExp(`export interface ${name} \\{([\\s\\S]*?)\\n\\}`));
  assert.ok(m, `api.ts: interface ${name}`);
  return [...m[1].matchAll(/^ {2}(\w+)\??:/gm)].map((x) => x[1]).sort();
}

test("the commands the Rust app registers and the events it sends are the ones backend.ts knows", () => {
  const lib = read("src-tauri/src/lib.rs");
  const handler = lib.match(/generate_handler!\[([\s\S]*?)\]/);
  assert.ok(handler, "generate_handler! in lib.rs");
  // (the window, the tray's menu and the updates are the shared package's: "update::get_update")
  const registered = handler[1].split(",").map((s) => s.trim().split("::").pop()).filter(Boolean);
  assert.deepEqual([...registered].sort(), [...backend.COMMANDS].sort());
  for (const [name, value] of [["STATE_EVENT", backend.STATE_EVENT], ["UPDATE_EVENT", backend.UPDATE_EVENT]]) {
    assert.ok(lib.includes(`pub const ${name}: &str = "${value}";`), name);
    assert.ok(read("src/lib/api.ts").includes(`"${value}"`), `api.ts documents ${value}`);
  }
  // the shared package sends "<events>://<name>"
  assert.match(lib, /events: "duo",/);
  assert.equal(backend.OPEN_UPDATE_EVENT, "duo://open-update");
  assert.match(shared("app-shell/src/window.rs"), /event\("open-update"\)/);
  assert.ok(read("src/lib/api.ts").includes(`"${backend.OPEN_UPDATE_EVENT}"`));
});

test("the update status and offer have the same field names in Rust, api.ts and the mock", () => {
  assert.deepEqual(tsFields("UpdateStatus"), rustFields("updatestate.rs", "UpdateStatus", shared("app-kit/src/updatestate.rs")));
  assert.deepEqual(Object.keys(mock.updateState("offer", false)).sort(), tsFields("UpdateStatus"));
  // Offer: what serde sends (the address and the checksum are #[serde(skip)]: they never reach the page)
  const offer = shared("app-kit/src/updater.rs").match(/pub struct Offer \{([\s\S]*?)\n\}/)[1];
  const sent = [...offer.matchAll(/(#\[serde\(skip\)\]\s*)?pub (\w+):/g)].filter((m) => !m[1]).map((m) => m[2]).sort();
  assert.deepEqual(sent, ["mandatory", "notes", "size", "version"]);
  assert.deepEqual(tsFields("UpdateOffer"), sent);
  assert.deepEqual(Object.keys(mock.updateState("offer", false).offer).sort(), sent);
});

test("the settings and status field names are the same in Rust and in api.ts (and in the mock)", () => {
  assert.deepEqual(tsFields("Settings"), rustFields("crates/duo-core/src/config.rs", "Settings"));
  assert.deepEqual(Object.keys(mock.defaultSettings()).sort(), tsFields("Settings"));
  assert.deepEqual(tsFields("Session"), rustFields("crates/duo-engine/src/status.rs", "SessionStatus"));
  assert.deepEqual(tsFields("LinkStats"), rustFields("crates/duo-engine/src/status.rs", "LinkStats"));
  assert.deepEqual(tsFields("Stages"), rustFields("crates/duo-core/src/stages.rs", "Stages"));
  assert.deepEqual(tsFields("PairingPrompt"), rustFields("crates/duo-engine/src/status.rs", "PairingPrompt"));
});

test("Bağlantıyı Test Et: the result and its state have the same fields in Rust, api.ts and the mock", () => {
  assert.deepEqual(tsFields("LinkTestResult"), rustFields("crates/duo-core/src/proto.rs", "LinkTestResult"));
  assert.deepEqual(tsFields("LinkTestState"), rustFields("crates/duo-engine/src/status.rs", "LinkTestState"));
  const s = mock.sceneState("sender-idle", 1_000_000);
  assert.deepEqual(Object.keys(s.linkTest).sort(), tsFields("LinkTestState"));
  for (const kind of ["good", "poor", "lossy"]) assert.deepEqual(Object.keys(mock.sampleLinkTest(kind)).sort(), tsFields("LinkTestResult"));
  // the grades and presets Rust can send are the ones the UI knows
  const rust = read("crates/duo-core/src/link.rs");
  for (const g of ["excellent", "good", "fair", "poor"]) assert.ok(rust.includes(`"${g}"`), g);
  for (const p of ["text", "balanced", "motion"]) assert.ok(rust.includes(`"${p}"`), p);
  for (const k of ["ethernet", "wifi24", "wifi5", "wifi"]) assert.ok(read("crates/duo-engine/src/net.rs").includes(`"${k}"`), k);
});

test("mock: Bağlantıyı Test Et runs about 3 s, ends with a verdict and a running session comes back", async () => {
  const opt = await lib("options");
  const m = mock.createMock("?mock=sender-streaming");
  const before = await m.call("get_state");
  assert.equal(before.session.phase, "streaming");
  let s = await m.call("test_link", { id: before.trusted[0].id });
  assert.equal(s.linkTest.running, true);
  assert.equal(s.session.phase, "idle", "the session pauses for the test");
  // (a busy computer's timers run late: wait for the end, not for a time)
  for (let i = 0; i < 100 && s.linkTest.running; i++) {
    await new Promise((r) => setTimeout(r, 200));
    s = await m.call("get_state");
  }
  assert.equal(s.linkTest.running, false);
  assert.equal(s.linkTest.progress, 1);
  assert.ok(opt.PRESETS.some((p) => p.id === s.linkTest.result.preset), s.linkTest.result.preset);
  assert.equal(s.linkTest.result.peerName, before.trusted[0].name);
  assert.equal(s.session.phase, "streaming", "and resumes afterwards");
  // an unknown device does nothing
  s = await m.call("test_link", { id: "nope" });
  assert.equal(s.linkTest.running, false);
});

test("the tray and Ctrl+Alt+D count sharing as on exactly like the window's button", async () => {
  const opt = await lib("options");
  const rust = read("crates/duo-engine/src/service.rs");
  const m = rust.match(/pub const RETRYING_ERRORS: \[&str; \d+\] = \[([^\]]*)\]/);
  assert.ok(m, "RETRYING_ERRORS in service.rs");
  assert.deepEqual([...m[1].matchAll(/"(\w+)"/g)].map((x) => x[1]), [...opt.RETRYING_ERRORS]);
  // the phases that count as "on" (sessionActive) are the ones sharing_active() lists
  const fn = rust.slice(rust.indexOf("pub fn sharing_active"), rust.indexOf("pub fn sharing_active") + 600);
  const on = fn.match(/((?:Phase::\w+ \| )*Phase::\w+) => true/)[1].split(" | ").map((p) => p.replace("Phase::", "").toLowerCase()).sort();
  const blank = { peerId: "", error: "" };
  const ts = ["idle", "searching", "connecting", "pairing", "streaming", "paused"].filter((phase) => opt.sessionActive({ ...blank, phase })).sort();
  assert.deepEqual(on, ts);
  // and the receiver "Paylaşımı Başlat" connects to is the same: tray.rs labels by the same rule
  assert.match(read("src-tauri/src/tray.rs"), /sharing_active/);
});

test("Kodla Bağlan in the mock: a code shown counts down, a typed one connects over a direct path, a bad one says why", async () => {
  const st = mock.sceneState("sender-idle", Date.now());
  assert.equal(st.code.active, false);
  const shown = mock.sampleCode("shown", st, 1000);
  assert.match(shown.code.code, /^\d{3}-\d{3}-\d{3}$/);
  assert.ok(shown.code.expiresAt > 1000 + 500_000);
  const done = mock.sampleCode("connected", st, 1000);
  assert.equal(done.session.path, "codeDirect");
  assert.equal(done.session.phase, "streaming");
  for (const kind of ["failed", "expired"]) assert.ok(isKey(mock.sampleCode(kind, st, 1000).code.hint), kind);
});
