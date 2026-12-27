/**
 * "Dosya Aktarımı" as text (pure; tested with node --test): what the files card, the file notice (routes/toast) and
 * the tray say about a transfer on its way, how the last one ended, and why files cannot go right now.
 */
import type { AppState, FileOutcome, FileProgress } from "./api";
import { fill, isKey, t, type Key, type Lang } from "./i18n";
import { fileSize as bytes, pctText } from "./format";

/** Why nothing can be sent now ("" = files can go): no session, the setting off here, or not taken over there. */
export function sendBlock(app: AppState): Key | "" {
  if (!app.settings.fileTransfer) return "filesSettingOff";
  const live = app.session.phase === "streaming" || app.session.phase === "paused";
  if (!live) return "filesNoSession";
  return app.session.files ? "" : "filesPeerOff";
}

/** The headline of an outcome: "3 dosya geldi", "rapor.pdf gönderildi", "Dosyalar gönderilemedi". */
export function outcomeTitle(o: FileOutcome, lang: Lang): string {
  if (!o.ok) return t(lang, o.incoming ? "filesReceiveFailed" : "filesSendFailed");
  const one = o.items <= 1 && o.name !== "";
  const key: Key = o.incoming ? (one ? "filesGotOne" : "filesGotMany") : one ? "filesSentOne" : "filesSentMany";
  return fill(t(lang, key), { name: o.name, n: Math.max(o.files, o.items) });
}

/** The line under it: why it did not work, or the size (and where it was saved, for files that came in). */
export function outcomeDetail(o: FileOutcome, folder: string, lang: Lang): string {
  if (!o.ok) return o.reason && isKey(o.reason) ? t(lang, o.reason) : t(lang, "fileErrUnknown");
  const size = bytes(o.bytes, lang);
  return o.incoming && folder ? `${size} · ${fill(t(lang, "filesSavedIn"), { folder })}` : size;
}

/** A transfer on its way: the headline ("Tatil gönderiliyor +2 öğe daha") and the numbers line. */
export function progressTitle(p: FileProgress, lang: Lang): string {
  const key: Key = p.preparing ? "filesPreparing" : p.incoming ? "filesReceiving" : "filesSending";
  const more = p.items > 1 ? ` ${fill(t(lang, "filesMore"), { n: p.items - 1 })}` : "";
  return fill(t(lang, key), { name: p.name }) + more;
}

export function progressDetail(p: FileProgress, lang: Lang): string {
  if (p.preparing) return "";
  const parts = [`${bytes(p.bytes, lang)} / ${bytes(p.total, lang)}`, pctText(progressPct(p), lang)];
  if (p.files > 1) parts.push(fill(t(lang, "filesCount"), { done: p.doneFiles, n: p.files }));
  if (p.rate > 0) parts.push(fill(t(lang, "filesRate"), { rate: bytes(p.rate, lang) }));
  return parts.join(" · ");
}

/** 0..100, whole (an empty transfer is done). */
export function progressPct(p: FileProgress): number {
  if (p.total <= 0) return p.preparing ? 0 : 100;
  return Math.min(100, Math.floor((p.bytes * 100) / p.total));
}
