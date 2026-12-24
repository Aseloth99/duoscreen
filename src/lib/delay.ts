/**
 * "Gecikme Nereden Geliyor?": the picture's delay in its four parts (both computers measure their half) and the one
 * sentence that says what holds it up. Pure helpers (tested with node --test).
 */
import type { Key } from "./i18n";
import type { LinkStats, Session, Stages } from "./api";
import type { Tone } from "./link";

export type PartId = "prepare" | "network" | "decode" | "show";

export interface DelayPart {
  id: PartId;
  key: Key;
  tip: Key;
  ms: number;
  /** Part of the whole delay, 0..1. */
  share: number;
}

const PARTS: readonly { id: PartId; key: Key; tip: Key; of: (s: Stages) => number }[] = [
  { id: "prepare", key: "delayPrepare", tip: "delayPrepareTip", of: (s) => s.prepareMs },
  { id: "network", key: "delayNetwork", tip: "delayNetworkTip", of: (s) => s.networkMs },
  { id: "decode", key: "delayDecode", tip: "delayDecodeTip", of: (s) => s.decodeMs },
  { id: "show", key: "delayShow", tip: "delayShowTip", of: (s) => s.showMs },
];

/** The parts in the order the picture goes through them; empty while one side has not measured (an older version). */
export function delayParts(s: Stages): DelayPart[] {
  if (!s.known) return [];
  const parts = PARTS.map((p) => ({ id: p.id, key: p.key, tip: p.tip, ms: Math.max(0, p.of(s)) }));
  const total = parts.reduce((a, p) => a + p.ms, 0);
  if (!(total > 0)) return [];
  // (a phone hands the picture to its screen inside the decoding step: no "Screen 0 ms" for it)
  return parts.filter((p) => p.id !== "show" || p.ms > 0).map((p) => ({ ...p, share: p.ms / total }));
}

/** Under this whole delay (ms) with hardly a late picture, nothing needs explaining. */
const SMOOTH_MS = 45;
/** Late pictures in a minute that somebody notices. */
const LATE_MANY = 3;

const inSoftware = (name: string) => /software|yazılım/i.test(name);

/** What the delay mostly comes from, in one sentence with what helps; null while it is not measured. */
export function delayReason(link: LinkStats, s: Session): { key: Key; tone: Tone } | null {
  const parts = delayParts(link.stages);
  if (!parts.length) return null;
  const total = parts.reduce((a, p) => a + p.ms, 0);
  const late = link.lateMinute >= LATE_MANY;
  if (total < SMOOTH_MS && !late) return { key: "delaySmooth", tone: "ok" };
  const shaky = link.lossPct >= 1 || link.jitterMs >= 6 || link.rttMs >= 15;
  const top = parts.reduce((a, p) => (p.ms > a.ms ? p : a));
  // pictures that come late now and then on a shaky network are the network's, whatever the average says
  if (top.id === "network" || (late && shaky)) {
    if (s.path === "codeDirect") return { key: "delayFar", tone: "warn" };
    return { key: shaky ? "delayShaky" : "delayTooBig", tone: "warn" };
  }
  if (top.share < 0.4) return { key: late ? "delayLate" : "delayMixed", tone: "muted" };
  if (top.id === "prepare") return { key: s.encoderSoftware ? "delayEncodeSoftware" : "delayEncodeBusy", tone: "warn" };
  if (top.id === "decode") return { key: inSoftware(s.decoder) ? "delayDecodeSoftware" : "delayDecodeBusy", tone: "warn" };
  return { key: "delayScreen", tone: "warn" };
}
