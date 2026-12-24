/**
 * The fixed choices of Settings and the rules that pick a list's order or a default (pure; tested with node --test).
 */
import type { Key } from "./i18n";
import type { CodecPref, FecPref, LinkKind, LinkTestResult, Monitor, Peer, Role, Session, TrustedDevice } from "./api";

/** Resolution limits: 0x0 = no limit. */
export const RESOLUTIONS: readonly { w: number; h: number; label: string }[] = [
  { w: 0, h: 0, label: "" },
  { w: 3840, h: 2160, label: "3840×2160" },
  { w: 2560, h: 1440, label: "2560×1440" },
  { w: 1920, h: 1080, label: "1920×1080" },
  { w: 1280, h: 720, label: "1280×720" },
];
export const FPS_CHOICES: readonly number[] = [30, 60, 120];
export const BITRATE_CHOICES: readonly number[] = [10, 20, 40, 80, 150];
export const FEC_CHOICES: readonly { id: FecPref; key: Key }[] = [
  { id: "auto", key: "fecAuto" },
  { id: "off", key: "fecOff" },
  { id: "low", key: "fecLow" },
  { id: "medium", key: "fecMedium" },
  { id: "high", key: "fecHigh" },
];
export const CODEC_CHOICES: readonly { id: CodecPref; key: Key }[] = [
  { id: "auto", key: "codecAuto" },
  { id: "sharp", key: "codecSharp" },
  { id: "h264", key: "codecH264" },
];

/** Quality presets: one press sets the codec, the frame rate and the bitrate cap ("Özel" = anything else). */
export const PRESETS: readonly { id: "text" | "balanced" | "motion"; key: Key; codec: CodecPref; maxFps: number; maxBitrateMbps: number }[] = [
  { id: "text", key: "presetText", codec: "sharp", maxFps: 60, maxBitrateMbps: 40 },
  { id: "balanced", key: "presetBalanced", codec: "auto", maxFps: 60, maxBitrateMbps: 40 },
  { id: "motion", key: "presetMotion", codec: "h264", maxFps: 120, maxBitrateMbps: 80 },
];

export type PresetId = (typeof PRESETS)[number]["id"];

/** The preset the settings match, or "custom". */
export function presetOf(s: { codec: CodecPref; maxFps: number; maxBitrateMbps: number }): string {
  return PRESETS.find((p) => p.codec === s.codec && p.maxFps === s.maxFps && p.maxBitrateMbps === s.maxBitrateMbps)?.id ?? "custom";
}
/** The text of each link kind of a connection test ("" = not known). */
export const LINK_KIND_KEY: Record<LinkKind, Key> = { "": "linkUnknown", ethernet: "linkEthernet", wifi24: "linkWifi24", wifi5: "linkWifi5", wifi: "linkWifi" };
/**
 * The link a connection test's verdict names: the one that limits the picture. Wi-Fi on either computer (the
 * weaker band first) before Ethernet; "" when neither side knows its link.
 */
export function limitingLink(r: Pick<LinkTestResult, "linkLocal" | "linkRemote">): LinkKind {
  for (const k of ["wifi24", "wifi", "wifi5", "ethernet"] as const) {
    if (r.linkLocal === k || r.linkRemote === k) return k;
  }
  return "";
}
/** The words for a connection test's reasons (`verdict_reasons` in duo-core/src/link.rs). */
export const REASON_KEY: Record<string, Key> = {
  spikesPoor: "ltWhySpikesPoor",
  spikesFair: "ltWhySpikesFair",
  lossPoor: "ltWhyLossPoor",
  lossFair: "ltWhyLossFair",
  slowPoor: "ltWhySlowPoor",
  slowFair: "ltWhySlowFair",
  jitterFair: "ltWhyJitterFair",
};

/** Wi-Fi bands from weakest to strongest ("wifi" = band not known). */
const WIFI: readonly LinkKind[] = ["wifi24", "wifi", "wifi5"];
const isWifi = (k: LinkKind) => WIFI.includes(k);

/**
 * Which computer a fair / poor connection test points at, and how sure that is:
 * - one on Wi-Fi, the other wired: the Wi-Fi one ("ltWeakOne");
 * - one on Wi-Fi, the other's link not known: maybe the Wi-Fi one ("ltWeakOneMaybe");
 * - one wired, the other not known: most likely the unknown one ("ltWeakOtherUnknown");
 * - both on Wi-Fi: it cannot be told; on different known bands the weaker band is named ("ltWeakBothBand"),
 *   else "ltWeakBoth";
 * - both wired: the router, a switch or a cable in between ("ltWeakWired");
 * - nothing known: "ltWeakUnknown".
 * `name` / `link` are the computer named and its link ("" when none is).
 */
export function weakSide(
  r: Pick<LinkTestResult, "linkLocal" | "linkRemote" | "peerName">,
  localName: string,
): { key: Key; name: string; link: LinkKind } {
  const sides = [
    { name: localName, link: r.linkLocal ?? "" },
    { name: r.peerName, link: r.linkRemote ?? "" },
  ] as const;
  const [a, b] = sides;
  const wifi = sides.filter((x) => isWifi(x.link));
  if (wifi.length === 2) {
    const [x, y] = [WIFI.indexOf(a.link), WIFI.indexOf(b.link)];
    // only two known, different bands say anything (a band not known is not "stronger")
    if (a.link !== "wifi" && b.link !== "wifi" && x !== y) {
      const weaker = x < y ? a : b;
      return { key: "ltWeakBothBand", name: weaker.name, link: weaker.link };
    }
    return { key: "ltWeakBoth", name: "", link: "" };
  }
  if (wifi.length === 1) {
    const w = wifi[0];
    const other = w === a ? b : a;
    return { key: other.link === "ethernet" ? "ltWeakOne" : "ltWeakOneMaybe", name: w.name, link: w.link };
  }
  if (a.link === "ethernet" && b.link === "ethernet") return { key: "ltWeakWired", name: "", link: "" };
  if (a.link === "ethernet" || b.link === "ethernet") {
    const unknown = a.link === "ethernet" ? b : a;
    return { key: "ltWeakOtherUnknown", name: unknown.name, link: "" };
  }
  return { key: "ltWeakUnknown", name: "", link: "" };
}

/** What a quality recommendation sets (the fields "Öneriyi Uygula" writes). */
export interface Quality {
  codec: CodecPref;
  maxFps: number;
  maxBitrateMbps: number;
  fec: FecPref;
}
export interface Recommendation extends Quality {
  /** The preset it starts from (the backend's verdict). */
  preset: PresetId;
  /** Changed on top of the preset (bitrate, frame rate or error correction): shown as "Metin (uyarlanmış)". */
  adjusted: boolean;
}

/** The parity share each error correction choice sends on top of the picture ("auto" starts at about 5 %). */
const FEC_SHARE: Record<FecPref, number> = { auto: 0.05, off: 0, low: 0.1, medium: 0.2, high: 0.35 };

/**
 * "Bağlantıyı Test Et": the quality to use, from the preset the backend picked plus what the numbers ask for. A
 * preset alone barely changes anything on a lossy Wi-Fi link (Metin and Dengeli are both 60 fps and 40 Mbps), so:
 * - loss: a fixed error correction share that covers it (Otomatik only raises it after the loss was seen, a step
 *   behind Wi-Fi's bursts): over 5 % Yüksek, over 2 % Orta, from 0.5 % Düşük, else Otomatik;
 * - throughput: the picture plus its parity at most half of what was measured, a third on a lossy or spiky link
 *   (Wi-Fi's retries and the other traffic need the rest), as one of the bitrate choices, never above the preset;
 * - frames: at the lowest bitrate 30 fps (fewer, sharper frames), and 120 fps only with the preset's full bitrate.
 */
export function recommend(r: Pick<LinkTestResult, "preset" | "lossPct" | "rttP99Ms" | "jitterMs" | "throughputMbps">): Recommendation {
  const base = PRESETS.find((p) => p.id === r.preset) ?? PRESETS[1];
  const fec: FecPref = r.lossPct > 5 ? "high" : r.lossPct > 2 ? "medium" : r.lossPct >= 0.5 ? "low" : "auto";
  const rough = r.lossPct > 2 || r.rttP99Ms > 40 || r.jitterMs > 10;
  const budget = Math.max(0, r.throughputMbps || 0) * (rough ? 1 / 3 : 1 / 2);
  const fits = BITRATE_CHOICES.filter((b) => b <= base.maxBitrateMbps && b * (1 + FEC_SHARE[fec]) <= budget);
  const maxBitrateMbps = fits.length ? Math.max(...fits) : BITRATE_CHOICES[0];
  const maxFps = maxBitrateMbps <= BITRATE_CHOICES[0] ? 30 : maxBitrateMbps < base.maxBitrateMbps ? Math.min(base.maxFps, 60) : base.maxFps;
  const adjusted = maxBitrateMbps !== base.maxBitrateMbps || maxFps !== base.maxFps || fec !== "auto";
  return { preset: base.id, codec: base.codec, maxFps, maxBitrateMbps, fec, adjusted };
}

/** The recommendation is what the settings are now. */
export function recommendationInUse(s: Quality, r: Quality): boolean {
  return s.codec === r.codec && s.maxFps === r.maxFps && s.maxBitrateMbps === r.maxBitrateMbps && s.fec === r.fec;
}

/** The rows of the "now / recommended" comparison, and whether each one changes. */
export const QUALITY_FIELDS = ["codec", "maxFps", "maxBitrateMbps", "fec"] as const;
export function qualityChanges(now: Quality, rec: Quality): Record<(typeof QUALITY_FIELDS)[number], boolean> {
  return { codec: now.codec !== rec.codec, maxFps: now.maxFps !== rec.maxFps, maxBitrateMbps: now.maxBitrateMbps !== rec.maxBitrateMbps, fec: now.fec !== rec.fec };
}

export const ROLE_CHOICES: readonly { id: Exclude<Role, "none">; key: Key }[] = [
  { id: "sender", key: "roleSenderShort" },
  { id: "receiver", key: "roleReceiverShort" },
];

/** Which resolution choice is shown as picked: an exact match, else "no limit" for 0, else the nearest smaller one. */
export function resolutionIndex(w: number, h: number): number {
  const exact = RESOLUTIONS.findIndex((r) => r.w === w && r.h === h);
  if (exact >= 0) return exact;
  if (!(w > 0)) return 0;
  const smaller = RESOLUTIONS.findIndex((r) => r.w > 0 && r.w <= w);
  return smaller >= 0 ? smaller : RESOLUTIONS.length - 1;
}

/** The bitrate choice nearest to a stored value (the backend accepts 5-150). */
export function nearestChoice(choices: readonly number[], v: number): number {
  return choices.reduce((best, c) => (Math.abs(c - v) < Math.abs(best - v) ? c : best), choices[0]);
}

/** "Ekran Boyutu" choices (the extended screen's shorter side), as `SCREEN_SIZES` in duo-core/src/config.rs. */
export const SCREEN_SIZES: readonly number[] = [0, 720, 900, 1080, 1200, 1440, 1800];

/** The receiver's monitor the picture goes to (`pick_present` in duo-media/src/monitors.rs): the chosen one, else the
 * primary, else the first. */
export function presentMonitorOf(monitors: readonly Monitor[], wanted: string): Monitor | null {
  return (wanted ? monitors.find((m) => m.id === wanted) : undefined) ?? monitors.find((m) => m.primary) ?? monitors[0] ?? null;
}

/** An extended screen of `size` (shorter side) in a monitor's shape, even numbers; null = the monitor's own size
 * (`sized_screen` in duo-core/src/negotiate.rs). */
export function sizedScreen(w: number, h: number, size: number): { w: number; h: number } | null {
  const short = Math.min(w, h);
  if (!size || !w || !h || size >= short) return null;
  const s = size / short;
  const even = (v: number) => Math.max(2, Math.round(v * s)) & ~1;
  return { w: even(w), h: even(h) };
}

/** "Ekran Boyutu" buttons for a monitor: its own size first, then the smaller ones largest first (at most four, the
 * ones nearest to it). Only sizes of exactly the monitor's shape are offered (2880x1620 -> 1920x1080, not
 * 2132x1200: a virtual display driver has the common sizes). A stored choice that is not in the list (another
 * monitor) still shows, so it can be seen. */
export function screenSizeChoices(w: number, h: number, current: number): { size: number; w: number; h: number }[] {
  const own = { size: 0, w, h };
  const short = Math.min(w, h);
  const smaller = SCREEN_SIZES.filter((s) => s > 0 && (Math.max(w, h) * s) % short === 0)
    .map((size) => ({ size, ...(sizedScreen(w, h, size) ?? { w: 0, h: 0 }) }))
    .filter((c) => c.w > 0)
    .reverse()
    .slice(0, 4);
  if (current && !smaller.some((c) => c.size === current)) {
    const c = sizedScreen(w, h, current);
    if (c) smaller.push({ size: current, ...c });
  }
  return [own, ...smaller];
}

/** The monitor the backend will capture for "Automatic": the virtual display if there is one, else the primary. */
export function autoCaptureMonitor(monitors: readonly Monitor[]): Monitor | null {
  return monitors.find((m) => m.virtual) ?? monitors.find((m) => m.primary) ?? monitors[0] ?? null;
}

/** Monitors in the order they are listed: virtual first (the one to share), then the primary, then the rest. */
export function sortedMonitors(monitors: readonly Monitor[]): Monitor[] {
  const rank = (m: Monitor) => (m.virtual ? 0 : m.primary ? 1 : 2);
  return [...monitors].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

/** One row of the sender's list of extra displays: what was found on the network, plus paired PCs that are offline. */
export interface PeerRow {
  id: string;
  name: string;
  addr: string;
  paired: boolean;
  online: boolean;
  busy: boolean;
  /** This is the PC the session is with right now. */
  current: boolean;
  /** Paired, offline, and its network card is known: "Uyandır" (Wake-on-LAN). */
  canWake: boolean;
}

/**
 * The sender's list: receivers found on the network (senders found are not listed: they can't show anything) and the
 * paired PCs that are not around right now. Paired + online first, then new ones, then offline ones; by name inside.
 */
export function peerRows(peers: readonly Peer[], trusted: readonly TrustedDevice[], session: Session): PeerRow[] {
  const rows: PeerRow[] = [];
  const seen = new Set<string>();
  const live = session.phase !== "idle" && session.phase !== "error" ? session.peerId : "";
  for (const p of peers) {
    if (p.role === "sender" || seen.has(p.id)) continue;
    seen.add(p.id);
    const paired = p.paired || trusted.some((t) => t.id === p.id);
    rows.push({ id: p.id, name: p.name, addr: p.addr, paired, online: true, busy: p.busy && p.id !== live, current: p.id === live, canWake: false });
  }
  for (const t of trusted) {
    if (seen.has(t.id)) continue;
    seen.add(t.id);
    rows.push({ id: t.id, name: t.name, addr: t.lastAddr, paired: true, online: false, busy: false, current: t.id === live, canWake: !!t.canWake });
  }
  const rank = (r: PeerRow) => (r.paired && r.online ? 0 : r.online ? 1 : 2);
  return rows.sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

/**
 * What the big "Start Sharing" button would connect to, or why it can't: the only (or the first) paired PC that is
 * online and not busy. `reason` is the hint shown under a disabled button.
 */
export function startTarget(rows: readonly PeerRow[]): { id: string | null; reason: Key | null } {
  const paired = rows.filter((r) => r.paired);
  if (!paired.length) return { id: null, reason: "startNeedsPeer" };
  const ready = paired.find((r) => r.online && !r.busy);
  return ready ? { id: ready.id, reason: null } : { id: null, reason: "startNeedsOnline" };
}

/** The network the "Ortak ağ" warning is about: a public one whose warning the user has not closed. */
export function publicNetwork<T extends { name: string; category: string }>(networks: readonly T[], hidden: readonly string[]): T | null {
  return networks.find((n) => n.category === "public" && !hidden.includes(n.name)) ?? null;
}

/**
 * The extra display's full-screen picture is closed (Esc) while the user is not on the main page (Settings, the
 * wizard), where its big "Görüntüyü Yeniden Aç" button would be: the title bar then offers it.
 */
export function pictureClosedElsewhere(
  app: { settings: { role: Role }; firstRun?: boolean; session: Pick<Session, "phase" | "streamHidden"> } | null,
  view: string,
  wizard: boolean,
): boolean {
  if (!app || app.settings.role !== "receiver") return false;
  const closed = app.session.phase === "streaming" && app.session.streamHidden;
  return closed && (view !== "main" || wizard || !!app.firstRun);
}

/** Errors the backend keeps retrying by itself (the session is still "on"); the others need the user. */
export const RETRYING_ERRORS: readonly string[] = ["errCapture", "errExtend", "errEncoder", "errDecoder", "errNetwork", "errTimeout", "errUnknown"];

/**
 * The session is running or on its way (the big button then says "Stop Sharing"): streaming, connecting, paused,
 * searching for the paired PC, or an error the backend is retrying with a known peer.
 */
export function sessionActive(s: Session): boolean {
  if (s.phase === "error") return !!s.peerId && RETRYING_ERRORS.includes(s.error || "errUnknown");
  return s.phase === "streaming" || s.phase === "connecting" || s.phase === "paused" || s.phase === "searching";
}
