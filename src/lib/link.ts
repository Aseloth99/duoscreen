/**
 * The link-quality indicator: how many bars, which colour, which words; and the little history charts. Pure helpers
 * (tested with node --test); the backend decides the grade and the warning, the UI only shows them.
 */
import type { Key } from "./i18n";
import type { LinkGrade, LinkWarning, SessionPhase, Role } from "./api";

export type Tone = "ok" | "warn" | "bad" | "muted";

/** Bars lit out of four. */
export const GRADE_BARS: Record<LinkGrade, number> = { unknown: 0, excellent: 4, good: 3, fair: 2, poor: 1 };

export function gradeTone(g: LinkGrade): Tone {
  if (g === "excellent" || g === "good") return "ok";
  if (g === "fair") return "warn";
  if (g === "poor") return "bad";
  return "muted";
}

const GRADE_KEY: Record<LinkGrade, Key> = {
  unknown: "gradeUnknown",
  excellent: "gradeExcellent",
  good: "gradeGood",
  fair: "gradeFair",
  poor: "gradePoor",
};
export const gradeKey = (g: LinkGrade): Key => GRADE_KEY[g] ?? "gradeUnknown";

const WARNING_KEY: Record<Exclude<LinkWarning, "">, Key> = {
  weak24: "warnWeak24",
  highLoss: "warnHighLoss",
  highJitter: "warnHighJitter",
  lowBandwidth: "warnLowBandwidth",
};
/** The banner text for a warning; null = no banner. */
export function warningKey(w: LinkWarning): Key | null {
  return w ? (WARNING_KEY[w] ?? null) : null;
}

/** Tone of a single number: loss / jitter / RTT thresholds the user can read at a glance (the grade decides the banner). */
export function lossTone(pct: number): Tone {
  if (!(pct > 0)) return "ok";
  return pct < 1 ? "ok" : pct < 3 ? "warn" : "bad";
}
export function jitterTone(msv: number): Tone {
  if (!(msv > 0)) return "ok";
  return msv < 4 ? "ok" : msv < 10 ? "warn" : "bad";
}
export function rttTone(msv: number): Tone {
  if (!(msv > 0)) return "muted";
  return msv < 8 ? "ok" : msv < 25 ? "warn" : "bad";
}

const PHASE_KEY: Record<SessionPhase, Key> = {
  idle: "phaseIdle",
  searching: "phaseSearching",
  connecting: "phaseConnecting",
  pairing: "phasePairing",
  streaming: "phaseStreamingSender",
  paused: "phasePaused",
  error: "phaseError",
};
/** The heading of the status card; "streaming" reads differently on the two sides. */
export function phaseKey(p: SessionPhase, role: Role): Key {
  if (p === "streaming") return role === "receiver" ? "phaseStreamingReceiver" : "phaseStreamingSender";
  return PHASE_KEY[p] ?? "phaseIdle";
}
export function phaseTone(p: SessionPhase): Tone {
  if (p === "streaming") return "ok";
  if (p === "error") return "bad";
  if (p === "connecting" || p === "pairing" || p === "searching") return "warn";
  return "muted";
}

/**
 * A small area chart: the line and the filled area as SVG path data in a `w` x `h` box. The scale starts at 0 and
 * reaches the largest value (at least `minMax`, so a flat 0.2 ms line does not look like a mountain). Fewer than
 * two points draw nothing.
 */
export function sparkPaths(values: readonly number[], w: number, h: number, minMax = 1): { line: string; area: string; max: number } {
  const v = values.filter((x) => Number.isFinite(x)).map((x) => Math.max(0, x));
  if (v.length < 2) return { line: "", area: "", max: minMax };
  const max = Math.max(minMax, ...v);
  const step = w / (v.length - 1);
  const pad = 1;
  const pts = v.map((x, i) => [i * step, pad + (h - 2 * pad) * (1 - x / max)] as const);
  const r = (n: number) => Math.round(n * 10) / 10;
  const line = pts.map(([x, y], i) => `${i ? "L" : "M"}${r(x)} ${r(y)}`).join(" ");
  const area = `${line} L${r(w)} ${h} L0 ${h} Z`;
  return { line, area, max };
}
