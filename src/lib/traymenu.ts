/**
 * The tray icon's right-click menu as data (routes/menu/+page.svelte draws it, tests/traymenu.test.mjs checks it).
 *
 * The same entries, in the same order, as the native menu DuoScreen had and still falls back to (src-tauri/src/tray.rs
 * `rows`), in the family's skeleton (PulseTray's menu):
 *   [Güncelle · vX  ·  --]  ·  Göster / Gizle  ·  Ayarlar  ·  --  ·  [Paylaşımı Başlat / Durdur  ·  [Ana Ekranı Yansıt /
 *   Ekranı Genişlet] | Görüntüyü Yeniden Aç]  ·  [Dosya Gönder…]  ·  --  ·  Tema ▸  ·  --  ·  Çıkış
 * (Before a role is chosen there is only the welcome screen: no Ayarlar and no session entry.)
 * ("Dosya Gönder…" while the running session moves files: a tray icon is no drop target, so the files are chosen.)
 * The theme list (Sistem, Koyu, Açık) opens in place: this menu is a small page of its own, not a native menu with
 * sub-menus.
 */
import type { AppState, TrayMenuState } from "./api";
import { firstRows, quitRow, type Row, SEP, settingsRow, themeRows } from "./menurows";
import { sessionActive } from "./options";

/** The global shortcut, shown next to what it does (tray.rs HOTKEY). */
export const HOTKEY = "Ctrl+Alt+D";

export type MenuRow = Row<"share" | "mode" | "stream" | "files">;

export function menuRows(s: TrayMenuState, themeOpen: boolean): MenuRow[] {
  const rows: MenuRow[] = firstRows(s);
  if (s.role !== "none") rows.push(settingsRow("menuSettings"), SEP);
  const keys = s.hotkey ? HOTKEY : undefined;
  if (s.role === "sender") {
    rows.push(
      s.sharing
        ? { kind: "item", id: "share", icon: "stop", key: "stopSharing", keys, tone: "warn" }
        : { kind: "item", id: "share", icon: "play", key: "startSharing", keys, tone: "accent" },
    );
    // "Genişlet" <-> "Yansıt" in one click (only with a virtual display driver)
    if (s.displayMode === "extend") rows.push({ kind: "item", id: "mode", icon: "monitor", key: "menuToMirror", tone: "accent-2" });
    else if (s.displayMode === "mirror") rows.push({ kind: "item", id: "mode", icon: "expand", key: "menuToExtend", tone: "accent-2" });
  } else if (s.role === "receiver") {
    rows.push({ kind: "item", id: "stream", icon: "expand", key: "reopenStream", keys, tone: "accent", disabled: !s.streamHidden });
  }
  if (s.files) rows.push({ kind: "item", id: "files", icon: "send", key: "menuFiles", tone: "accent-2" });
  if (s.role !== "none") rows.push(SEP);
  rows.push(...themeRows(s.theme, themeOpen), SEP, quitRow);
  return rows;
}

/**
 * The menu's state from the app state, the way the backend builds it (tray.rs `menu_state`). The backend sends it
 * ready made; this copy feeds the mock (screenshots) and the tests.
 */
export function menuStateFrom(app: AppState, windowVisible: boolean, offer: string | null): TrayMenuState {
  const role = app.settings.role === "sender" || app.settings.role === "receiver" ? app.settings.role : "none";
  const driver = app.virtualDisplay?.state === "on" || app.virtualDisplay?.state === "off";
  return {
    displayMode: role === "sender" && driver && (app.displayMode === "extend" || app.displayMode === "mirror") ? app.displayMode : "",
    windowVisible,
    role,
    sharing: role === "sender" && sessionActive(app.session),
    streamHidden: role === "receiver" && app.session.streamHidden === true,
    hotkey: app.hotkeyActive === true,
    files: role !== "none" && app.session.files === true && (app.session.phase === "streaming" || app.session.phase === "paused"),
    offer: offer || null,
    theme: app.settings.theme,
    style: app.settings.style === "glass" ? "glass" : "neumorphic",
    accent: app.settings.accent,
    lang: app.settings.lang,
  };
}
