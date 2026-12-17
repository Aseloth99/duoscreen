/**
 * Pure rules behind Settings > Updates (tested with node --test): release notes split per version, the version
 * comparison, error codes to texts, the progress line. The store (update.svelte.ts) and the components use them.
 */
import { fill, t, type Key, type Lang } from "./i18n";
import type { UpdateStatus } from "./api";
import { pctText } from "./format";

// ---------------------------------------------------------------- versions

function parts(v: string): number[] | null {
  const t = (v ?? "").trim().replace(/^[vV]/, "");
  if (!/^\d+(\.\d+)*$/.test(t)) return null;
  return t.split(".").map(Number);
}

/** `a` is a higher version than `b` ("1.0.10" > "1.0.9"; "1.0" == "1.0.0"); garbage is never newer. Like updater.rs. */
export function isNewer(a: string, b: string): boolean {
  const x = parts(a);
  const y = parts(b);
  if (!x || !y) return false;
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0);
    if (d !== 0) return d > 0;
  }
  return false;
}

// ---------------------------------------------------------------- release notes

/** At most this much text is shown (the backend cuts at the same length). */
const MAX = 20000;

/** A line that is only a version ("1.0.2", "v1.0.2", "1.0.2:"): the head of one version's notes. */
const VERSION_LINE = /^[vV]?(\d+(?:\.\d+){1,3}):?$/;

/** Notes as plain text. They are never put on the page as markup: HTML (not what the publishing script sends, but a
 *  server may) is read in an inert document and only its text is kept; without a DOM the tags are dropped. */
export function notesToText(raw: string): string {
  const src = String(raw ?? "").replace(/\r\n?/g, "\n");
  if (!/<\/?[a-z][^>]*>/i.test(src)) return src.trim().slice(0, MAX);
  const withBreaks = src.replace(/<br\s*\/?>/gi, "\n").replace(/<\/(p|li|div|h[1-6])>/gi, "\n");
  let text: string;
  if (typeof DOMParser !== "undefined") {
    text = new DOMParser().parseFromString(withBreaks, "text/html").body.textContent ?? "";
  } else {
    text = withBreaks.replace(/<[^>]*>/g, "");
  }
  return text
    .replace(/[ \t]+\n/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim()
    .slice(0, MAX);
}

export interface NoteBlock {
  /** "1.0.2" (no "v"), or "" for notes that name no version. */
  version: string;
  text: string;
}

/**
 * The server may send the notes of several versions at once: "version\nnote" blocks separated by blank lines
 * ("1.0.2\n- fixed\n\n1.0.1\n- added"). Each block becomes one entry; a blank line inside one version's notes (a
 * block without a version line of its own) stays with that version. Versions the running app already has (`current`
 * or older) are left out. Notes without any version line come back as one entry with version "".
 */
export function splitNotes(raw: string, current: string): NoteBlock[] {
  const text = notesToText(raw);
  if (!text) return [];
  const blocks = text.split(/\n[ \t]*\n+/).map((b) => b.trim()).filter(Boolean);
  const out: NoteBlock[] = [];
  for (const b of blocks) {
    const [first, ...rest] = b.split("\n");
    const m = first.trim().match(VERSION_LINE);
    if (m) out.push({ version: m[1], text: rest.join("\n").trim() });
    else if (out.length > 0) out[out.length - 1].text = [out[out.length - 1].text, b].filter(Boolean).join("\n\n");
    else out.push({ version: "", text: b });
  }
  if (!out.some((n) => n.version)) return [{ version: "", text }];
  return out.filter((n) => !n.version || isNewer(n.version, current));
}

// ---------------------------------------------------------------- errors

/** The backend reports a code ("checksum", "http: 503", "network: dns error..."); the sentence is made in the UI.
 *  The detail goes into the text's `{n}` / `{e}` (see `errorText`). */
export function errorKey(raw: string): { key: Key; detail: string } {
  const at = (raw ?? "").indexOf(":");
  const code = (at < 0 ? raw ?? "" : raw.slice(0, at)).trim();
  const detail = at < 0 ? "" : raw.slice(at + 1).trim();
  const KEYS: Record<string, Key> = {
    checksum: "updateErrChecksum",
    size: "updateErrSize",
    too_large: "updateErrTooLarge",
    package: "updateErrPackage",
    arch: "updateErrArch",
    not_writable: "updateErrWrite",
    network: "updateErrNetwork",
    http: "updateErrHttp",
    url: "updateErrUrl",
    no_offer: "updateErrNoOffer",
    io: "updateErrIo",
  };
  return code in KEYS ? { key: KEYS[code], detail } : { key: "updateErrOther", detail: detail || (raw ?? "") };
}

/** The whole sentence for a failure, in `lang`: "Güncelleme tamamlanamadı: <reason> Kullandığınız sürüm ...". */
export function errorText(raw: string, lang: Lang): string {
  const { key, detail } = errorKey(raw);
  const reason = fill(t(lang, key), { n: detail, e: detail });
  return fill(t(lang, "updateFailed"), { error: reason });
}

// ---------------------------------------------------------------- sizes and progress

/** "800 B", "512 KB", "10.4 MB" (a point for decimals in both languages, like the rest of the app). */
export function bytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "—";
  if (n < 1024) return `${Math.round(n)} B`;
  if (n < 1024 * 1024) return `${Math.round(n / 1024)} KB`;
  const mb = n / (1024 * 1024);
  return `${mb < 100 ? mb.toFixed(1) : mb.toFixed(0)} MB`;
}

/** Download speed: "2.1 MB/s"; "" when not known. */
export function rate(bytesPerSecond: number): string {
  return bytesPerSecond > 0 && Number.isFinite(bytesPerSecond) ? `${bytes(bytesPerSecond)}/s` : "";
}

/** Whole percent of the download, or null when the size is not known. */
export function percent(done: number, total: number): number | null {
  return total > 0 ? Math.min(100, Math.floor((done / total) * 100)) : null;
}

/** "45% · 4.7 MB / 10.4 MB · 2.1 MB/s" (Turkish "%45 · ..."); without a known size just what came so far. */
export function progressText(done: number, total: number, speed: number, lang: Lang): string {
  const out: string[] = [];
  const pct = percent(done, total);
  if (pct !== null) out.push(pctText(pct, lang));
  out.push(total > 0 ? `${bytes(done)} / ${bytes(total)}` : bytes(done));
  const r = rate(speed);
  if (r) out.push(r);
  return out.join(" · ");
}

// ---------------------------------------------------------------- the title-bar indicator

/** What the small indicator in the title bar says: nothing, the offer ("Güncelle · vX"), or that a downloaded update
 *  waits for the session to end ("Güncelleme Bekliyor · vX"). */
export function indicator(u: UpdateStatus | null): { key: Key; version: string } | null {
  if (!u?.offer) return null;
  const pending = u.waitingFor === "session" && (u.phase.state === "ready" || u.phase.state === "downloading");
  return { key: pending ? "updatePendingPill" : "menuUpdate", version: u.offer.version };
}
