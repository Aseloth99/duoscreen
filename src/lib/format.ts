/**
 * Number and text formatting for the UI (pure; tested with node --test), the way the other apps write them: "47,3 MB/sn"
 * and "%2,5" in Turkish, "47.3 MB/s" and "2.5%" in English. Components use the ones of tr.ts, which know the language.
 */
import type { Lang } from "./i18n";

/** A number with its decimals: "12,3" / "12.3". */
export function num(v: number, digits: number, lang: Lang): string {
  const s = v.toFixed(digits);
  return lang === "tr" ? s.replace(".", ",") : s;
}

/** The percent sign around a number that is already written out. */
export function pctText(value: number | string, lang: Lang): string {
  return lang === "tr" ? `%${value}` : `${value}%`;
}

/** "800 B", "512 KB", "10,4 MB". */
export function size(bytes: number, lang: Lang): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "—";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  const mb = bytes / (1024 * 1024);
  return `${num(mb, mb < 100 ? 1 : 0, lang)} MB`;
}

/** "2,1 MB/sn" / "2.1 MB/s". */
export function rate(bytesPerSecond: number, lang: Lang): string {
  return `${size(bytesPerSecond, lang)}/${lang === "tr" ? "sn" : "s"}`;
}

/** A small percentage with one decimal below 10 ("0.4%", "12%"); "0%" for nothing. */
export function lossPct(v: number, lang: Lang): string {
  if (!Number.isFinite(v) || v <= 0) return pctText(0, lang);
  return pctText(num(v, v < 10 ? 1 : 0, lang), lang);
}

/** Milliseconds: one decimal below 10 ms ("3.4 ms"), whole above ("27 ms"); "—" when not known (0 or less). */
export function ms(v: number, lang: Lang): string {
  if (!Number.isFinite(v) || v <= 0) return "—";
  return `${num(v, v < 10 ? 1 : 0, lang)} ms`;
}

/** Megabits per second: "18.4 Mbps", "120 Mbps"; "—" when nothing flows. */
export function mbps(v: number, lang: Lang): string {
  if (!Number.isFinite(v) || v <= 0) return "—";
  return `${num(v, v < 100 ? 1 : 0, lang)} Mbps`;
}

/** A file size: "820 B", "14.2 KB", "3.4 MB", "1.27 GB" (1024 steps; one decimal below 100, two for GB below 10). */
export function fileSize(n: number, lang: Lang): string {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  if (i === 0) return `${Math.round(v)} B`;
  const digits = i >= 3 && v < 10 ? 2 : v < 100 ? 1 : 0;
  return `${num(v, digits, lang)} ${units[i]}`;
}

/** A wired link's speed from Mbit/s: "2,5 Gbit/sn" (Turkish, as Windows writes it there) / "2.5 Gbit/s"; whole
 * numbers without a decimal ("1 Gbit/sn", "10 Gbit/s"). The same text as duo-core cable.rs `speed_text`. */
export function gbitText(mbps: number, lang: Lang): string {
  const g = mbps / 1000;
  const s = num(g, Math.abs(g - Math.round(g)) < 0.05 ? 0 : 1, lang);
  return `${s} Gbit/${lang === "tr" ? "sn" : "s"}`;
}

/** "1920×1080"; "" while the size is not known. */
export function resolution(w: number, h: number): string {
  return w > 0 && h > 0 ? `${w}×${h}` : "";
}

/** The 6-digit pairing code as two groups of three: "482 913" (whatever spacing the backend used). */
export function pairCode(code: string): string {
  const d = (code ?? "").replace(/\D/g, "");
  return d.length === 6 ? `${d.slice(0, 3)} ${d.slice(3)}` : (code ?? "").trim();
}

/** "Kodla Bağlan": what the user typed, grouped as they type: "482913" -> "482-913", "482913275" -> "482-913-275".
 * Only digits are kept (spaces, dashes, anything else dropped), at most 9. */
export function groupCode(text: string): string {
  const d = (text ?? "").replace(/\D/g, "").slice(0, 9);
  return [d.slice(0, 3), d.slice(3, 6), d.slice(6, 9)].filter(Boolean).join("-");
}

/** The 9 digits of a complete code, or null (the backend accepts the same: any grouping, exactly 9 digits). */
export function codeDigits(text: string): string | null {
  const t = (text ?? "").trim();
  if (!/^[\d\s._-]*$/.test(t)) return null;
  const d = t.replace(/\D/g, "");
  return d.length === 9 ? d : null;
}

/** "Kodla Bağlan": the time left on a code as a clock, "9:41" (0:00 once it has run out). */
export function codeTimeLeft(expiresAt: number, now: number): string {
  return duration(secondsLeft(expiresAt, now));
}

/** Whole seconds left until `expiresAt` (unix ms), never below 0. */
export function secondsLeft(expiresAt: number, now: number): number {
  return Math.max(0, Math.ceil((expiresAt - now) / 1000));
}

/** Elapsed time as a clock: "0:42", "12:05", "1:02:09". */
export function elapsed(sinceMs: number, now: number): string {
  if (!(sinceMs > 0) || now < sinceMs) return "0:00";
  let s = Math.floor((now - sinceMs) / 1000);
  const h = Math.floor(s / 3600);
  s -= h * 3600;
  const m = Math.floor(s / 60);
  s -= m * 60;
  const two = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
}

/** A length of time as a clock: 42 -> "0:42", 3725 -> "1:02:05". */
export function duration(seconds: number): string {
  return elapsed(1, 1 + Math.max(0, Math.floor(seconds)) * 1000);
}

/** When a session started, short: "11 Ara 02:15" / "11 Dec 02:15" (local time). */
export function when(unixMs: number, lang: Lang): string {
  const d = new Date(unixMs);
  const day = new Intl.DateTimeFormat(lang === "tr" ? "tr-TR" : "en-GB", { day: "numeric", month: "short" }).format(d);
  const two = (n: number) => String(n).padStart(2, "0");
  return `${day} ${two(d.getHours())}:${two(d.getMinutes())}`;
}

/** The fingerprint in readable groups of four: "AB12 CD34 EF56 …" (the backend may send it plain or grouped). */
export function fingerprint(fp: string): string {
  const raw = (fp ?? "").replace(/[^0-9a-fA-F]/g, "").toUpperCase();
  if (raw.length < 8) return fp ?? "";
  return (raw.match(/.{1,4}/g) ?? []).join(" ");
}

/**
 * The address typed into "Pair by Address": an IPv4 address or a host name, optionally with ":port". Returns the
 * cleaned text, or null when it can't be an address (the dialog then keeps its button disabled).
 */
export function parseAddress(input: string): string | null {
  const s = (input ?? "").trim();
  if (!s || s.length > 253) return null;
  const m = s.match(/^([^:\s]+)(?::(\d{1,5}))?$/);
  if (!m) return null;
  const host = m[1];
  if (m[2] !== undefined) {
    const port = Number(m[2]);
    if (!(port >= 1 && port <= 65535)) return null;
  }
  if (/^\d+(\.\d+){3}$/.test(host)) {
    if (!host.split(".").every((p) => Number(p) <= 255 && String(Number(p)) === p)) return null;
  } else if (/^[\d.]+$/.test(host)) {
    return null; // "192.168.1" and the like
  } else if (!/^[A-Za-z0-9]([A-Za-z0-9-]{0,62})(\.[A-Za-z0-9]([A-Za-z0-9-]{0,62}))*$/.test(host)) {
    return null;
  }
  return s;
}

/** A port typed into Settings: a whole number from 1024 to 65000 (the app needs this one and the next two). */
export function parsePort(input: string | number): number | null {
  const n = typeof input === "number" ? input : Number(String(input).trim());
  return Number.isInteger(n) && n >= 1024 && n <= 65000 ? n : null;
}
