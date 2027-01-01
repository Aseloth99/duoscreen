/**
 * DEV ONLY: a fake backend for the vite dev server (layout work and screenshots without the app). backend.ts imports
 * it dynamically behind `import.meta.env.DEV`, so it never ships. Everything here is made up: names, addresses,
 * fingerprints. Pick a scene with the URL: `?mock=sender-streaming&theme=dark&lang=tr&style=glass` (see SCENES), and an
 * update state with `&update=offer` (see UPDATE_SCENES). "Dosya Aktarımı": `&files=sending|receiving|got|failed` (a
 * transfer under way or its outcome), `&touch=on` (touch and pen in a session with control on). "Kodla Bağlan":
 * `&code=shown|searching|trying|connected|failed|expired` (the code card in that state; "connected" streams over a
 * direct path).
 */
import type { Accent, AppState, CodeLink, ExtendSide, LinkStats, LinkTestResult, Monitor, Peer, Session, SessionRecord, Settings, TrustedDevice, UpdateStatus } from "./api";
import type { Backend, Command } from "./backend";
import { ACCENTS } from "./prefs";
import { menuStateFrom } from "./traymenu";

export const SCENES = [
  "welcome",
  "sender-idle",
  "sender-empty",
  "sender-streaming",
  "sender-weak",
  "sender-pairing",
  "receiver-waiting",
  "receiver-pairing",
  "receiver-streaming",
  "receiver-hidden",
  "receiver-error",
  "error",
  "settings",
] as const;
export type Scene = (typeof SCENES)[number];

/** A repeatable wobble, so every screenshot of a scene looks the same. */
function series(n: number, base: number, spread: number, seed: number): number[] {
  let x = seed;
  const out: number[] = [];
  for (let i = 0; i < n; i++) {
    x = (x * 1103515245 + 12345) % 2147483648;
    out.push(Math.max(0, base + ((x / 2147483648) * 2 - 1) * spread));
  }
  return out.map((v) => Math.round(v * 100) / 100);
}

export function defaultSettings(): Settings {
  return {
    role: "none",
    deviceName: "Masaüstü-PC",
    lang: "auto",
    theme: "system",
    style: "neumorphic",
    accent: "teal",
    autostart: true,
    autoConnect: true,
    displayMode: "auto",
    captureMonitor: "",
    presentMonitor: "",
    maxWidth: 0,
    maxHeight: 0,
    maxFps: 60,
    maxBitrateMbps: 40,
    codec: "auto",
    fec: "auto",
    basePort: 39500,
    highPriority: true,
    allowTearing: false,
    softwareDecode: false,
    softwareEncode: false,
    screenSize: 0,
    allowInput: false,
    batterySaver: true,
    adaptiveResolution: true,
    hotkey: true,
    clipboard: false,
    fileTransfer: true,
    audioToPeer: false,
    presentationMode: false,
    autoCheckUpdates: true,
    autoInstallUpdates: true,
    hiddenNetworkWarnings: [],
    rendezvousUrl: "",
  };
}

/** "Kodla Bağlan" off. */
export const idleCode = (): CodeLink => ({ active: false, mine: false, code: "", expiresAt: 0, stage: "", peerName: "", hint: "", detail: "" });

const idleSession = (): Session => ({
  phase: "idle",
  peerId: "",
  peerName: "",
  peerAddr: "",
  codec: "",
  codecNote: "",
  width: 0,
  height: 0,
  encoder: "",
  encoderSoftware: false,
  decoder: "",
  error: "",
  errorDetail: "",
  since: 0,
  streamHidden: false,
  sourceName: "",
  sourceVirtual: false,
  sourceWidth: 0,
  sourceHeight: 0,
  remoteInput: false,
  clipboard: false,
  touch: false,
  pen: false,
  files: false,
  powerSaving: "",
  powerFps: 0,
  powerReason: "",
  audio: false,
  cableMbps: 0,
  reducedWidth: 0,
  reducedHeight: 0,
  path: "",
});

const emptyLink = (): LinkStats => ({
  grade: "unknown",
  warning: "",
  rttMs: 0,
  jitterMs: 0,
  lossPct: 0,
  residualLossPct: 0,
  bitrateMbps: 0,
  targetMbps: 0,
  fps: 0,
  targetFps: 0,
  latencyMs: 0,
  fecPct: 0,
  recovered: 0,
  retransmits: 0,
  keyframes: 0,
  stages: { known: false, prepareMs: 0, networkMs: 0, decodeMs: 0, showMs: 0 },
  lateMinute: 0,
  history: { rttMs: [], lossPct: [], bitrateMbps: [], latencyMs: [] },
});

function goodLink(): LinkStats {
  return {
    grade: "excellent",
    warning: "",
    rttMs: 2.4,
    jitterMs: 0.6,
    lossPct: 0.1,
    residualLossPct: 0,
    bitrateMbps: 18.6,
    targetMbps: 40,
    fps: 60,
    targetFps: 60,
    latencyMs: 14,
    fecPct: 10,
    recovered: 12,
    retransmits: 3,
    keyframes: 1,
    stages: { known: true, prepareMs: 5.2, networkMs: 2.1, decodeMs: 2.6, showMs: 4.1 },
    lateMinute: 0,
    history: {
      rttMs: series(60, 2.4, 0.8, 7),
      lossPct: series(60, 0.1, 0.1, 3),
      bitrateMbps: series(60, 18, 9, 11),
      latencyMs: series(60, 14, 2.5, 5),
    },
  };
}

function weakLink(): LinkStats {
  return {
    grade: "poor",
    warning: "weak24",
    rttMs: 23,
    jitterMs: 14.2,
    lossPct: 4.6,
    residualLossPct: 0.8,
    bitrateMbps: 7.9,
    targetMbps: 9,
    fps: 30,
    targetFps: 30,
    latencyMs: 48,
    fecPct: 35,
    recovered: 418,
    retransmits: 96,
    keyframes: 7,
    stages: { known: true, prepareMs: 7.4, networkMs: 27.8, decodeMs: 4.6, showMs: 8.2 },
    lateMinute: 14,
    history: {
      rttMs: series(60, 22, 14, 9),
      lossPct: series(60, 4, 3.5, 4),
      bitrateMbps: series(60, 8, 3, 13),
      latencyMs: series(60, 46, 16, 2),
    },
  };
}

const MONITORS_SENDER: Monitor[] = [
  { id: "\\\\.\\DISPLAY1", name: "Dell U2723QE", width: 2560, height: 1440, hz: 144, virtual: false, primary: true },
  { id: "\\\\.\\DISPLAY3", name: "Virtual Display Driver", width: 1920, height: 1080, hz: 60, virtual: true, primary: false },
];
const MONITORS_RECEIVER: Monitor[] = [
  { id: "\\\\.\\DISPLAY1", name: "Dahili Ekran", width: 2880, height: 1620, hz: 120, virtual: false, primary: true },
  { id: "\\\\.\\DISPLAY2", name: "LG 24MP59", width: 1920, height: 1080, hz: 75, virtual: false, primary: false },
];

const LAPTOP: Peer = { id: "b7e1-44c2", name: "Salon-Laptop", addr: "192.168.1.23", role: "receiver", paired: true, busy: false, lastSeenMs: 0 };
const OFFICE: Peer = { id: "c9a0-11f8", name: "Çalışma-Odası", addr: "192.168.1.41", role: "receiver", paired: false, busy: false, lastSeenMs: 0 };
const TRUST_LAPTOP: TrustedDevice = { id: LAPTOP.id, name: LAPTOP.name, lastAddr: LAPTOP.addr, pairedAt: Date.UTC(2026, 11, 2, 18, 40), canWake: false };
const TRUST_OLD: TrustedDevice = { id: "f00d-7a31", name: "Eski-Dizüstü", lastAddr: "192.168.1.77", pairedAt: Date.UTC(2026, 10, 20, 9, 5), canWake: true };
const TRUST_DESKTOP: TrustedDevice = { id: "a1b2-c3d4", name: "Masaüstü-PC", lastAddr: "192.168.1.10", pairedAt: Date.UTC(2026, 11, 2, 18, 40), canWake: false };

export function sceneState(scene: Scene, now: number): AppState {
  const settings = defaultSettings();
  const s: AppState = {
    version: "1.1.0",
    settings,
    identity: { id: "a1b2-c3d4", name: "Masaüstü-PC", fingerprint: "3F9A 1C07 B2E4 58D1 9A6C 0E73 44B8 D2F5", addrs: ["192.168.1.10"] },
    session: idleSession(),
    link: emptyLink(),
    peers: [],
    trusted: [],
    pairing: { active: false, code: "", peerName: "", peerId: "", incoming: false, localConfirmed: false, expiresAt: 0, result: "" },
    monitors: MONITORS_SENDER,
    caps: {
      gpu: "NVIDIA GeForce RTX 4070",
      encoders: ["H.264 4:2:0 — NVIDIA H.264 Encoder MFT", "HEVC 4:4:4 — NVIDIA HEVC Encoder MFT", "H.264 4:2:0 — Microsoft H.264 (yazılım, işlemcide)"],
      decoders: ["Microsoft H.264 (D3D11)", "Microsoft HEVC (D3D11)"],
      sharpText: true,
      encoderFallback: false,
      softwareEncoder: true,
    },
    firstRun: false,
    autostartActive: true,
    virtualDisplay: { state: "on", driver: "Virtual Display Driver by MTT", monitor: "Virtual Display Driver" },
    displayMode: "extend",
    extend: { attachedByApp: true, width: 2560, height: 1440, error: "", wanted: { width: 2880, height: 1620, hz: 60 }, exact: false, side: "left" },
    networks: [{ name: "Ev-5G", category: "private" }],
    hotkeyActive: true,
    hotkeyTaken: false,
    linkTest: { running: false, progress: 0, peerName: "", error: "", errorDetail: "", result: null },
    files: { active: null, last: null, folder: "D:\\İndirilenler\\DuoScreen" },
    presentation: { active: false, windows: "" },
    code: idleCode(),
  };
  const receiver = scene.startsWith("receiver");
  settings.role = scene === "welcome" ? "none" : receiver ? "receiver" : "sender";
  if (receiver) {
    settings.deviceName = "Salon-Laptop";
    s.identity = { id: LAPTOP.id, name: "Salon-Laptop", fingerprint: "77C2 E019 5B3A 0D94 C1F8 2E6B 9047 A3DD", addrs: ["192.168.1.23"] };
    s.monitors = MONITORS_RECEIVER;
    s.caps = { gpu: "Intel(R) Iris(R) Xe Graphics", encoders: ["Intel Quick Sync H.264 Encoder MFT"], decoders: ["Microsoft H.264 (D3D11)", "Microsoft HEVC (D3D11)", "Microsoft H.264 (yazılım)"], sharpText: true, encoderFallback: false, softwareEncoder: true };
  }
  switch (scene) {
    case "welcome":
      s.firstRun = true;
      s.autostartActive = false;
      settings.autostart = false;
      break;
    case "sender-empty":
      break;
    case "sender-idle":
    case "settings":
      s.peers = [LAPTOP, OFFICE];
      s.trusted = [TRUST_LAPTOP, TRUST_OLD];
      break;
    case "sender-streaming":
    case "sender-weak": {
      s.peers = [{ ...LAPTOP, busy: true }, OFFICE];
      s.trusted = [TRUST_LAPTOP];
      s.session = {
        ...idleSession(),
        phase: "streaming",
        peerId: LAPTOP.id,
        peerName: LAPTOP.name,
        peerAddr: LAPTOP.addr,
        codec: "H.264 4:2:0",
        codecNote: scene === "sender-weak" ? "" : "sharpPeerCannot",
        width: 1920,
        height: 1080,
        encoder: "NVIDIA H.264 Encoder MFT",
        decoder: "Microsoft H.264 (D3D11)",
        since: now - 754_000,
        sourceName: "Virtual Display Driver",
        sourceVirtual: true,
        sourceWidth: 2560,
        sourceHeight: 1440,
        files: true,
        path: "lan",
      };
      s.link = scene === "sender-weak" ? weakLink() : goodLink();
      break;
    }
    case "sender-pairing":
      s.peers = [LAPTOP, OFFICE];
      s.trusted = [TRUST_LAPTOP];
      s.session = { ...idleSession(), phase: "pairing", peerId: OFFICE.id, peerName: OFFICE.name, peerAddr: OFFICE.addr, since: now - 4000 };
      s.pairing = { active: true, code: "482913", peerName: OFFICE.name, peerId: OFFICE.id, incoming: false, localConfirmed: false, expiresAt: now + 54_000, result: "" };
      break;
    case "receiver-waiting":
      s.trusted = [TRUST_DESKTOP];
      break;
    case "receiver-pairing":
      s.session = { ...idleSession(), phase: "pairing", peerId: TRUST_DESKTOP.id, peerName: "Masaüstü-PC", peerAddr: "192.168.1.10", since: now - 3000 };
      s.pairing = { active: true, code: "482 913", peerName: "Masaüstü-PC", peerId: TRUST_DESKTOP.id, incoming: true, localConfirmed: true, expiresAt: now + 41_000, result: "" };
      break;
    case "receiver-streaming":
    case "receiver-hidden":
      s.trusted = [TRUST_DESKTOP];
      s.session = {
        ...idleSession(),
        phase: "streaming",
        peerId: TRUST_DESKTOP.id,
        peerName: "Masaüstü-PC",
        peerAddr: "192.168.1.10",
        codec: "HEVC 4:4:4",
        codecNote: "sharpActive",
        width: 1920,
        height: 1080,
        encoder: "NVIDIA HEVC Encoder MFT",
        decoder: "Microsoft HEVC (D3D11)",
        since: now - 3_725_000,
        streamHidden: scene === "receiver-hidden",
        files: true,
        path: "lan",
      };
      s.link = goodLink();
      break;
    case "receiver-error":
      // the sender went away mid-session: the receiver says so until "End Session" (or the next session)
      s.trusted = [TRUST_DESKTOP];
      s.session = {
        ...idleSession(),
        phase: "error",
        peerId: TRUST_DESKTOP.id,
        peerName: "Masaüstü-PC",
        peerAddr: "192.168.1.10",
        error: "errTimeout",
        errorDetail: "no packets from the sender for 6 seconds",
        since: now - 12_000,
      };
      break;
    case "error":
      s.peers = [LAPTOP];
      s.trusted = [TRUST_LAPTOP];
      s.session = {
        ...idleSession(),
        phase: "error",
        peerId: LAPTOP.id,
        peerName: LAPTOP.name,
        peerAddr: LAPTOP.addr,
        error: "errCapture",
        errorDetail: "DXGI_ERROR_ACCESS_LOST (0x887A0026): the desktop switched (UAC prompt or lock screen)",
        since: now - 9000,
      };
      break;
  }
  return s;
}

// ---------------------------------------------------------------- updates

export const UPDATE_SCENES = ["none", "offer", "downloading", "ready", "failed", "installing", "updated", "mandatory"] as const;
export type UpdateScene = (typeof UPDATE_SCENES)[number];

/** Made-up notes of three versions in the server's "version\nnote" block form (1.1.0 is the running one: left out). */
const NOTES = [
  "1.1.2",
  "- Güncelleme artık ekran paylaşımı bitene kadar bekliyor; açık oturum kesilmiyor.",
  "- Bağlantı Kalitesi kartında gecikme grafiği daha akıcı.",
  "",
  "1.1.1",
  "- Wi-Fi'da kısa kopmalardan sonra yeniden bağlanma daha hızlı.",
  "- Keskin Yazı açıkken imleç rengi düzeltildi.",
  "",
  "1.1.0",
  "- İlk sürüm.",
].join("\n");

/** A session holds an install back (like `session_busy` in shell.rs). */
export function sessionBusy(s: AppState): boolean {
  return ["streaming", "paused", "connecting", "pairing"].includes(s.session.phase) || s.pairing.active;
}

/** The update status of a scene; `busy` = a sharing session runs (what a downloaded update then waits for). */
export function updateState(scene: UpdateScene, busy: boolean): UpdateStatus {
  const u: UpdateStatus = {
    current: "1.1.0",
    offer: { version: "1.1.2", notes: NOTES, size: 10_916_352, mandatory: scene === "mandatory" },
    phase: { state: "idle" },
    done: 0,
    total: 0,
    waitingFor: "",
    updatedFrom: "",
    dev: false,
  };
  switch (scene) {
    case "none":
      u.offer = null;
      break;
    case "updated":
      u.offer = null;
      u.current = "1.1.2";
      u.updatedFrom = "1.1.0";
      break;
    case "downloading":
      u.phase = { state: "downloading" };
      u.done = 4_412_000;
      u.total = 10_916_352;
      u.waitingFor = busy ? "session" : "";
      break;
    case "ready":
      u.phase = { state: "ready" };
      u.done = u.total = 10_916_352;
      u.waitingFor = busy ? "session" : "window";
      break;
    case "failed":
      u.phase = { state: "failed", error: "checksum" };
      break;
    case "installing":
      u.phase = { state: "installing" };
      break;
  }
  return u;
}

function sceneFrom(search: string): Scene {
  const q = new URLSearchParams(search).get("mock") ?? "sender-streaming";
  return (SCENES as readonly string[]).includes(q) ? (q as Scene) : "sender-streaming";
}

/** The fake backend: answers every command like the real one would (roughly) and repeats the state every second. */
/** The virtual display is off ("off": driver there) or missing ("none"): the main screen is what gets shared. */
export function virtualOff(s: AppState, how: "off" | "none") {
  s.virtualDisplay = how === "off" ? { state: "off", driver: "Virtual Display Driver by MTT", monitor: "Linux FHD" } : { state: "none", driver: "", monitor: "" };
  if (s.settings.role !== "receiver") {
    s.monitors = s.monitors.filter((m) => !m.virtual);
    // with a driver "auto" still extends (the monitor goes on for the session); without one it mirrors
    s.displayMode = how === "off" ? "extend" : "mirror";
    s.extend = { attachedByApp: false, width: 0, height: 0, error: "", wanted: null, exact: false, side: "right" };
    if (s.session.phase === "streaming" && how === "none")
      s.session = { ...s.session, sourceName: s.monitors[0]?.name ?? "", sourceVirtual: false, sourceWidth: 2560, sourceHeight: 1440, width: 2560, height: 1440 };
  }
}

/** "Son Oturumlar": a few made-up sessions, the newest first. */
export function sampleHistory(now: number): SessionRecord[] {
  const h = 3_600_000;
  const rec = (ago: number, seconds: number, role: "sender" | "receiver", peerName: string, more: Partial<SessionRecord>): SessionRecord => ({
    started: now - ago,
    seconds,
    role,
    peerName,
    codec: "HEVC 4:4:4",
    width: 1920,
    height: 1080,
    fps: 59.8,
    latencyMs: 14.2,
    lossPct: 0.1,
    mbps: 18.4,
    end: "",
    ...more,
  });
  return [
    rec(2 * h, 5420, "sender", "Salon-Laptop", {}),
    rec(26 * h, 1310, "sender", "Salon-Laptop", { codec: "H.264 4:2:0", fps: 57.1, latencyMs: 31, lossPct: 2.4, mbps: 24.9, end: "errNetwork" }),
    rec(50 * h, 640, "receiver", "Masaüstü-PC", { fps: 60, latencyMs: 11.8, lossPct: 0, mbps: 12.2 }),
  ];
}

/**
 * A finished "Bağlantıyı Test Et": good 5 GHz Wi-Fi (Dengeli), a poor 2.4 GHz link (Metin), or the lossy, spiky
 * 5 GHz laptop of a real report (wired sender; poor because of 519 ms spikes, with 4 % loss).
 */
export function sampleLinkTest(kind: "good" | "poor" | "lossy"): LinkTestResult {
  const at = Date.UTC(2026, 11, 11, 4, 30);
  if (kind === "good")
    return { rttP50Ms: 3.1, rttP99Ms: 14.2, jitterMs: 1.8, lossPct: 0.2, throughputMbps: 186, linkLocal: "ethernet", linkRemote: "wifi5", grade: "good", preset: "balanced", reasons: [], peerName: "Salon-Laptop", at, path: "lan" };
  if (kind === "lossy")
    return { rttP50Ms: 4.2, rttP99Ms: 519, jitterMs: 6.1, lossPct: 4, throughputMbps: 87, linkLocal: "ethernet", linkRemote: "wifi5", grade: "poor", preset: "text", reasons: ["spikesPoor", "lossFair"], peerName: "WIN-M18VPLLG427", at, path: "lan" };
  return { rttP50Ms: 9.6, rttP99Ms: 118, jitterMs: 14.5, lossPct: 6.4, throughputMbps: 18, linkLocal: "ethernet", linkRemote: "wifi24", grade: "poor", preset: "text", reasons: ["spikesPoor", "lossPoor", "slowPoor", "jitterFair"], peerName: "Salon-Laptop", at, path: "lan" };
}

/** "Kodla Bağlan" for the screenshots: the code card in one state (the session follows for "connected"). */
export function sampleCode(kind: string, state: AppState, now: number): Pick<AppState, "code" | "session" | "link"> {
  const other = state.settings.role === "receiver" ? "Masaüstü-PC" : "Yurt-Laptop";
  const base = { ...idleCode(), active: true };
  const shown = { ...base, mine: true, code: "482-913-275", expiresAt: now + 541_000 };
  const keep = { session: state.session, link: state.link };
  switch (kind) {
    case "shown":
      return { ...keep, code: { ...shown, stage: "published" } };
    case "searching":
      return { ...keep, code: { ...base, stage: "published" } };
    case "trying":
      return { ...keep, code: { ...base, stage: "trying", peerName: other } };
    case "connected":
      return {
        code: { ...base, stage: "connected", peerName: other },
        session: { ...idleSession(), phase: "streaming", peerId: "c0de-0001", peerName: other, peerAddr: "203.0.113.40", codec: "H.264 4:2:0", codecNote: "sharpPeerCannot", width: 1920, height: 1080, encoder: "NVIDIA H.264 Encoder MFT", decoder: "Microsoft H.264 (D3D11)", since: now - 95_000, path: "codeDirect" },
        link: goodLink(),
      };
    case "failed":
      return { ...keep, code: { ...idleCode(), stage: "failed", hint: "codeHintBlocked", detail: "212 probes sent, 0 arrived, 0 answered" } };
    case "expired":
      return { ...keep, code: { ...idleCode(), mine: true, stage: "expired", hint: "codeHintNotFound", detail: "no computer answered with this code" } };
  }
  return { ...keep, code: idleCode() };
}

/** "Dosya Aktarımı" for the screenshots and tests: a transfer under way or the last outcome. */
export function sampleFiles(kind: string, folder: string, now: number): AppState["files"] {
  const base = { active: null, last: null, folder };
  switch (kind) {
    case "sending":
    case "receiving":
      return {
        ...base,
        active: { incoming: kind === "receiving", name: "Tatil Fotoğrafları", items: 3, files: 148, doneFiles: 61, bytes: 734_003_200, total: 1_825_361_100, rate: 48_500_000, preparing: false },
      };
    case "got":
      return { ...base, last: { incoming: true, ok: true, name: "sunum.pptx", items: 3, files: 3, bytes: 52_428_800, reason: "", at: now - 4000, seq: 1 } };
    case "failed":
      return { ...base, last: { incoming: false, ok: false, name: "yedek.zip", items: 1, files: 0, bytes: 0, reason: "fileErrDisk", at: now - 4000, seq: 1 } };
    default:
      return base;
  }
}

/** `&lang=en`: the made-up names in English too, for the English screenshots. */
const ENGLISH: [string, string][] = [
  ["Salon-Laptop", "Living-Room-Laptop"],
  ["Çalışma-Odası", "Study-PC"],
  ["Masaüstü-PC", "Desktop-PC"],
  ["Eski-Dizüstü", "Old-Laptop"],
  ["Dahili Ekran", "Built-in Display"],
  ["Ev-5G", "Home-5G"],
  ["İndirilenler", "Downloads"],
];
function inEnglish(state: AppState): AppState {
  return JSON.parse(ENGLISH.reduce((text, [tr, en]) => text.replaceAll(tr, en), JSON.stringify(state)));
}

export function createMock(search: string): Backend {
  const params = new URLSearchParams(search);
  let state = sceneState(sceneFrom(search), Date.now());
  const theme = params.get("theme");
  if (theme === "dark" || theme === "light" || theme === "system") state.settings.theme = theme;
  const lang = params.get("lang");
  if (lang === "tr" || lang === "en") state.settings.lang = lang;
  if (lang === "en") state = inEnglish(state);
  const style = params.get("style");
  if (style === "glass" || style === "neumorphic") state.settings.style = style;
  const accent = params.get("accent");
  if (accent && accent in ACCENTS) state.settings.accent = accent as Accent;
  // ?vd=off|none: the virtual display is not on (sender: the helper card; a session mirrors the main screen)
  const vd = params.get("vd");
  if (vd === "off" || vd === "none") virtualOff(state, vd);
  // ?input=on: the sender allows control from the receiver (a running session shows it on both sides)
  if (params.get("input") === "on") {
    state.settings.allowInput = true;
    if (state.session.phase === "streaming") state.session.remoteInput = true;
  }
  // ?clip=on: "Panoyu Paylaş" on (a running session shows it)
  if (params.get("clip") === "on") {
    state.settings.clipboard = true;
    if (state.session.phase === "streaming") state.session.clipboard = true;
  }
  // ?touch=on: control on, and the receiver's touch screen and pen work in the running session
  if (params.get("touch") === "on") {
    state.settings.allowInput = true;
    if (state.session.phase === "streaming") Object.assign(state.session, { remoteInput: true, touch: true, pen: true });
  }
  // ?files=sending|receiving|got|failed: "Dosya Aktarımı" under way, or how the last one ended
  const files = params.get("files");
  if (files) state.files = sampleFiles(files, state.files.folder, Date.now());
  // ?linktest=done|running|poor|lossy: "Bağlantıyı Test Et" finished (good 5 GHz Wi-Fi / poor 2.4 GHz / lossy and
  // spiky 5 GHz) or under way
  const lt = params.get("linktest");
  if (lt === "done" || lt === "poor" || lt === "lossy") {
    const r = sampleLinkTest(lt === "done" ? "good" : lt);
    // the extra display sees the same numbers from its own side: the sender's name, the two links swapped
    const mine = state.settings.role === "receiver" ? { ...r, peerName: "Masaüstü-PC", linkLocal: r.linkRemote, linkRemote: r.linkLocal } : r;
    state.linkTest = { running: false, progress: 1, peerName: mine.peerName, error: "", errorDetail: "", result: mine };
  }
  if (lt === "running") state.linkTest = { running: true, progress: 0.42, peerName: "Salon-Laptop", error: "", errorDetail: "", result: null };
  // ?power=local|remote (&reason=low|saver): "Pilde Güç Tasarrufu" holds a running session at 30 fps
  const power = params.get("power");
  if ((power === "local" || power === "remote") && state.session.phase === "streaming") {
    state.session.powerSaving = power;
    state.session.powerFps = 30;
    state.session.powerReason = params.get("reason") === "saver" ? "saver" : "low";
  }
  // ?audio=1: the sender's sound plays on the receiver; ?cable=2500: both wired at 2.5 Gbit/s
  if (params.get("audio") === "1" && state.session.phase === "streaming") state.session.audio = true;
  const cable = Number(params.get("cable"));
  if (cable >= 1000 && state.session.phase === "streaming") state.session.cableMbps = cable;
  // ?present=hint|held: "Sunum Modu" during the session (Windows' notifications: suggest "Rahatsız Etme" / held)
  const present = params.get("present");
  if ((present === "hint" || present === "held") && state.session.phase === "streaming") {
    state.settings.presentationMode = true;
    state.presentation = { active: true, windows: state.settings.role === "sender" ? present : "" };
  }
  // ?mode=mirror: the sender mirrors although a virtual display driver is there (the tray offers "Ekranı Genişlet")
  if (params.get("mode") === "mirror" && state.settings.role === "sender") {
    state.settings.displayMode = "mirror";
    state.displayMode = "mirror";
    state.virtualDisplay = { ...state.virtualDisplay, state: "off" };
  }
  // ?screen=1080: the receiver's "Ekran Boyutu" (the extended screen's shorter side)
  const screen = Number(params.get("screen"));
  if (screen > 0 && state.settings.role === "receiver") state.settings.screenSize = screen;
  // ?enc=sw|fallback: the sender encodes on the CPU ("Yazılımla Kodla" on, or the graphics card's encoder kept failing)
  const enc = params.get("enc");
  if ((enc === "sw" || enc === "fallback") && state.settings.role === "sender") {
    state.settings.softwareEncode = enc === "sw";
    state.caps.encoderFallback = enc === "fallback";
    if (state.session.phase === "streaming") {
      const en = state.settings.lang === "en";
      state.session = { ...state.session, codec: "H.264 4:2:0", codecNote: "sharpOff", width: 1920, height: 1080, encoder: en ? "Microsoft H.264 (software, on the CPU)" : "Microsoft H.264 (yazılım, işlemcide)", encoderSoftware: true };
    }
  }
  // ?reduced=1080|1440: a bad link lowered the running session's stream to that size (a 4K stream in the demo)
  const reduced = Number(params.get("reduced"));
  if ((reduced === 1080 || reduced === 1440) && state.session.phase === "streaming") {
    [state.session.width, state.session.height] = [3840, 2160];
    [state.session.reducedWidth, state.session.reducedHeight] = reduced === 1080 ? [1920, 1080] : [2560, 1440];
  }
  // ?code=shown|searching|trying|connected|failed|expired: the "Kodla Bağlan" card in that state
  const codeScene = params.get("code");
  if (codeScene) Object.assign(state, sampleCode(codeScene, state, Date.now()));
  // ?net=public: Windows treats the network as public (the banner on both sides)
  if (params.get("net") === "public") state.networks = [{ name: "Ev-5G", category: "public" }];

  let history = params.get("history") === "none" ? [] : sampleHistory(Date.now());
  let seq = state.files.last?.seq ?? 0;
  let transferTimer: ReturnType<typeof setInterval> | null = null;
  const stopTransfer = () => {
    if (transferTimer !== null) clearInterval(transferTimer);
    transferTimer = null;
  };
  /** Like the backend: refused without a session that moves files, else ~3 s of progress, then the outcome. */
  const startTransfer = (paths: string[]) => {
    const name = paths[0].split(/[\\/]/).pop() || paths[0];
    const refuse = (reason: string) => {
      seq += 1;
      state.files = { ...state.files, last: { incoming: false, ok: false, name, items: paths.length, files: 0, bytes: 0, reason, at: Date.now(), seq } };
    };
    if (!state.settings.fileTransfer) return refuse("fileErrOff");
    if (!state.session.files || !["streaming", "paused"].includes(state.session.phase)) return refuse("fileErrNoSession");
    if (state.files.active) return refuse("fileErrBusy");
    const total = 84_000_000 * paths.length;
    const files = paths.length * 2;
    state.files = { ...state.files, active: { incoming: false, name, items: paths.length, files, doneFiles: 0, bytes: 0, total, rate: 0, preparing: false } };
    let step = 0;
    stopTransfer();
    transferTimer = setInterval(() => {
      step += 1;
      const a = state.files.active;
      if (!a) return stopTransfer();
      if (step >= 12) {
        stopTransfer();
        seq += 1;
        state.files = { ...state.files, active: null, last: { incoming: false, ok: true, name, items: paths.length, files, bytes: total, reason: "", at: Date.now(), seq } };
      } else {
        state.files = { ...state.files, active: { ...a, bytes: Math.round((total * step) / 12), doneFiles: Math.floor((files * step) / 12), rate: 112_000_000 } };
      }
      emit();
    }, 250);
  };
  const listeners = new Set<(s: AppState) => void>();
  const clone = () => structuredClone(state);
  const emit = () => listeners.forEach((cb) => cb(clone()));

  const upScene = params.get("update");
  let upd = updateState((UPDATE_SCENES as readonly string[]).includes(upScene ?? "") ? (upScene as UpdateScene) : "none", sessionBusy(state));
  const updListeners = new Set<(u: UpdateStatus) => void>();
  const emitUpdate = () => updListeners.forEach((cb) => cb(structuredClone(upd)));
  let downloadTimer: ReturnType<typeof setInterval> | null = null;
  /** A pretend download: ~4 s, then it waits for the session or "installs" (the mock never restarts). */
  function fakeDownload() {
    if (!upd.offer || downloadTimer) return;
    upd = { ...upd, phase: { state: "downloading" }, done: 0, total: upd.offer.size ?? 0 };
    downloadTimer = setInterval(() => {
      upd = { ...upd, done: Math.min(upd.total, upd.done + 550_000), waitingFor: sessionBusy(state) ? "session" : "" };
      if (upd.done >= upd.total) {
        clearInterval(downloadTimer!);
        downloadTimer = null;
        upd = sessionBusy(state) ? { ...upd, phase: { state: "ready" }, waitingFor: "session" } : { ...upd, phase: { state: "installing" }, waitingFor: "" };
      }
      emitUpdate();
    }, 200);
  }
  const updateCommands: Partial<Record<Command, (args: Record<string, unknown>) => unknown>> = {
    get_update: () => structuredClone(upd),
    check_update_now: async () => {
      await new Promise((done) => setTimeout(done, 700));
      if (params.get("check") === "fail") throw new Error("dns error: no such host");
      return upd.offer ? `offer:${upd.offer.version}` : "up_to_date";
    },
    start_update: () => {
      if (!upd.offer) throw new Error("no_offer");
      if (upd.phase.state === "ready") {
        if (!sessionBusy(state)) upd = { ...upd, phase: { state: "installing" }, waitingFor: "" };
      } else fakeDownload();
      queueMicrotask(emitUpdate);
      return null;
    },
    install_update_now: () => {
      if (upd.phase.state !== "ready") return false;
      upd = { ...upd, phase: { state: "installing" }, waitingFor: "" };
      queueMicrotask(emitUpdate);
      return true;
    },
    cancel_update: () => {
      if (upd.phase.state !== "downloading") return false;
      if (downloadTimer) clearInterval(downloadTimer);
      downloadTimer = null;
      upd = { ...upd, phase: { state: "idle" }, done: 0, total: 0, waitingFor: "" };
      queueMicrotask(emitUpdate);
      return true;
    },
    decline_update: () => !!upd.offer,
  };
  // Only the dynamic parts (the pairing countdown) need a tick; one second like the real backend. (unref: a node
  // test that builds a mock must not be kept alive by it.)
  const tick = setInterval(emit, 1000) as unknown as { unref?: () => void };
  tick.unref?.();

  const handlers: Partial<Record<Command, (args: Record<string, unknown>) => void>> = {
    save_settings: (a) => {
      state.settings = { ...state.settings, ...(a.settings as Partial<Settings>) };
      const m = state.settings.displayMode;
      state.displayMode = m === "auto" ? (state.virtualDisplay.state === "none" ? "mirror" : "extend") : m;
      state.autostartActive = state.settings.autostart;
    },
    set_role: (a) => {
      const role = a.role as Settings["role"];
      const keep = state.settings;
      state = sceneState(role === "receiver" ? "receiver-waiting" : "sender-idle", Date.now());
      state.settings = { ...keep, role };
    },
    reset_settings: () => {
      const { role, deviceName, autostart, basePort, autoConnect, displayMode, captureMonitor, presentMonitor, hiddenNetworkWarnings, rendezvousUrl } = state.settings;
      state.settings = { ...defaultSettings(), role, deviceName, autostart, basePort, autoConnect, displayMode, captureMonitor, presentMonitor, hiddenNetworkWarnings, rendezvousUrl };
    },
    set_autostart: (a) => {
      state.settings.autostart = !!a.enabled;
      state.autostartActive = !!a.enabled;
    },
    pair_device: (a) => {
      const p = state.peers.find((x) => x.id === a.id);
      if (!p) return;
      state.session = { ...idleSession(), phase: "pairing", peerId: p.id, peerName: p.name, peerAddr: p.addr, since: Date.now() };
      state.pairing = { active: true, code: "305 718", peerName: p.name, peerId: p.id, incoming: false, localConfirmed: false, expiresAt: Date.now() + 60_000, result: "" };
    },
    pair_address: (a) => {
      const addr = String(a.addr ?? "");
      state.session = { ...idleSession(), phase: "pairing", peerId: "e5e5-0101", peerName: addr, peerAddr: addr, since: Date.now() };
      state.pairing = { active: true, code: "916 240", peerName: addr, peerId: "e5e5-0101", incoming: false, localConfirmed: false, expiresAt: Date.now() + 60_000, result: "" };
    },
    confirm_pairing: (a) => {
      if (!a.accept) {
        state.pairing = { ...state.pairing, active: false, result: "rejected" };
        state.session = idleSession();
        return;
      }
      state.pairing = { ...state.pairing, localConfirmed: true };
      // The other side "confirms" a moment later.
      setTimeout(() => {
        const p = state.pairing;
        if (!p.active) return;
        state.trusted = [...state.trusted.filter((t) => t.id !== p.peerId), { id: p.peerId, name: p.peerName, lastAddr: state.session.peerAddr, pairedAt: Date.now(), canWake: false }];
        state.peers = state.peers.map((x) => (x.id === p.peerId ? { ...x, paired: true } : x));
        state.pairing = { ...p, active: false, result: "done" };
        state.session = idleSession();
        emit();
      }, 1500);
    },
    forget_device: (a) => {
      state.trusted = state.trusted.filter((t) => t.id !== a.id);
      state.peers = state.peers.map((x) => (x.id === a.id ? { ...x, paired: false } : x));
    },
    test_link: (a) => {
      const t = state.trusted.find((x) => x.id === a.id);
      if (!t || state.linkTest.running) return;
      const was = state.session;
      state.session = idleSession();
      state.link = emptyLink();
      state.linkTest = { running: true, progress: 0, peerName: t.name, error: "", errorDetail: "", result: null };
      let step = 0;
      const tick = setInterval(() => {
        step += 1;
        state.linkTest = { ...state.linkTest, progress: Math.min(1, step / 10) };
        if (step >= 10) {
          clearInterval(tick);
          state.linkTest = { running: false, progress: 1, peerName: t.name, error: "", errorDetail: "", result: { ...sampleLinkTest("good"), peerName: t.name, at: Date.now() } };
          // a session that ran comes back after the test
          if (was.phase === "streaming") state.session = { ...was, since: Date.now() };
        }
        emit();
      }, 300);
    },
    connect_device: (a) => {
      const p = state.peers.find((x) => x.id === a.id);
      if (!p) return;
      state.session = { ...sceneState("sender-streaming", Date.now()).session, peerId: p.id, peerName: p.name, peerAddr: p.addr, since: Date.now() };
      state.link = goodLink();
    },
    disconnect: () => {
      // like the backend: a running session ends, and an error shown with no session is cleared too; a code that
      // found the session is over
      if (state.code.stage === "connected") state.code = idleCode();
      state.session = idleSession();
      state.link = emptyLink();
    },
    show_stream: () => {
      state.session = { ...state.session, streamHidden: false };
    },
    // "Kodla Bağlan": a code shown here waits; a typed one is "found" and connected over a direct path in ~3 s
    // ("000-000-000" fails, to see the hint)
    code_new: () => {
      if (state.settings.role === "none") return;
      const d = String(Math.floor(Math.random() * 1e9)).padStart(9, "0");
      state.code = { ...idleCode(), active: true, mine: true, code: `${d.slice(0, 3)}-${d.slice(3, 6)}-${d.slice(6)}`, expiresAt: Date.now() + 600_000, stage: "published" };
    },
    code_join: (a) => {
      const digits = String(a.code ?? "").replace(/[\s._-]/g, "");
      if (!/^\d{9}$/.test(digits)) {
        state.code = { ...idleCode(), stage: "failed", hint: "codeHintFormat" };
        return;
      }
      state.code = { ...idleCode(), active: true, stage: "starting" };
      const steps: [number, () => void][] = [
        [600, () => (state.code = { ...state.code, stage: "published" })],
        [1400, () => (state.code = { ...state.code, stage: "found", peerName: state.settings.role === "receiver" ? "Masaüstü-PC" : "Yurt-Laptop" })],
        [1700, () => (state.code = { ...state.code, stage: "trying" })],
        [
          3200,
          () => {
            if (digits === "000000000") {
              state.code = { ...idleCode(), stage: "failed", hint: "codeHintBlocked", detail: "212 probes sent, 0 arrived, 0 answered" };
              return;
            }
            Object.assign(state, sampleCode("connected", state, Date.now()));
          },
        ],
      ];
      for (const [ms, f] of steps)
        setTimeout(() => {
          if (!state.code.active) return;
          f();
          emit();
        }, ms);
    },
    code_cancel: () => {
      state.code = idleCode();
    },
    // "Dosya Aktarımı": a pretend transfer of ~3 s (the mock has no files: the names stand for what was chosen)
    send_files: (a) => {
      const paths = Array.isArray(a.paths) ? (a.paths as string[]) : [];
      startTransfer(paths.length ? paths : ["rapor.pdf"]);
    },
    pick_files: (a) => {
      startTransfer(a.folders ? ["Proje"] : ["rapor.pdf", "tablo.xlsx"]);
    },
    cancel_transfer: () => {
      const a = state.files.active;
      if (!a) return;
      stopTransfer();
      seq += 1;
      state.files = { ...state.files, active: null, last: { incoming: a.incoming, ok: false, name: a.name, items: a.items, files: a.doneFiles, bytes: a.bytes, reason: "fileErrCancelled", at: Date.now(), seq } };
    },
    set_extend_side: (a) => {
      state.extend = { ...state.extend, side: a.side as ExtendSide };
    },
    add_virtual_mode: () => {
      // the driver offers the receiver's size now; the session starts again on it
      const w = state.extend.wanted;
      if (!w) return;
      state.extend = { ...state.extend, width: w.width, height: w.height, exact: true };
      if (state.session.sourceVirtual) state.session = { ...state.session, sourceWidth: w.width, sourceHeight: w.height };
    },
    open_windows_settings: (a) => {
      // the user "turns the virtual screen on" in Windows: noticed a moment later, like the backend's 2 s look
      if (a.page !== "display" || state.virtualDisplay.state === "on" || state.settings.role === "receiver") return;
      setTimeout(() => {
        state.virtualDisplay = { state: "on", driver: state.virtualDisplay.driver || "Virtual Display Driver by MTT", monitor: "Linux FHD" };
        state.monitors = [...state.monitors, { id: "DISPLAY#LNX0000#UID256", name: "Linux FHD", width: 1920, height: 1080, hz: 60, virtual: true, primary: false }];
        if (state.session.phase === "streaming" && state.settings.captureMonitor === "") {
          state.session = { ...state.session, sourceName: "Linux FHD", sourceVirtual: true, width: 1920, height: 1080 };
        }
        emit();
      }, 2500);
    },
  };

  return {
    async call(cmd, args) {
      const u = updateCommands[cmd];
      if (u) return u(args ?? {});
      const h = handlers[cmd];
      if (h) {
        h(args ?? {});
        queueMicrotask(emit);
      }
      if (cmd === "export_diagnostics") return "D:\\İndirilenler\\DuoScreen-tani-20261211-0215.zip";
      if (cmd === "session_history") return structuredClone(history);
      if (cmd === "wake_device") {
        if (!state.trusted.some((t) => t.id === args?.id && t.canWake)) throw new Error("this computer's network card address is not known yet");
        return 9;
      }
      if (cmd === "clear_session_history") return (history = []);
      // the tray menu (routes/menu): `?window=hidden` = the window is closed (the first entry says "Göster")
      if (cmd === "tray_menu_state") return menuStateFrom(clone(), params.get("window") !== "hidden", upd.offer?.version ?? null);
      if (["tray_menu_action", "tray_menu_size", "tray_menu_hide"].includes(cmd)) return null;
      if (["window_minimize", "window_toggle_maximize", "window_hide", "window_start_drag", "quit_app", "open_windows_settings", "open_received_folder", "toast_hide"].includes(cmd)) return null;
      if (cmd === "open_link") return true;
      return clone();
    },
    async onState(cb) {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    async onUpdate(cb) {
      updListeners.add(cb);
      return () => updListeners.delete(cb);
    },
    async onOpenSettings() {
      return () => {};
    },
    async onOpenUpdate() {
      // the mock has no tray
      return () => {};
    },
    async onMenu() {
      // nor a tray menu window to show: the menu page asks for its state when it loads
      return () => {};
    },
    async onToast() {
      // the notice page reads the state when it loads
      return () => {};
    },
    async onDragOver(cb) {
      // ?drag=over: files held over the window (the drop zone lit, for screenshots)
      if (params.get("drag") === "over") setTimeout(() => cb(true), 50);
      return () => {};
    },
  };
}
