/**
 * The tray icon's right-click menu as data (routes/menu/+page.svelte draws it, tests/traymenu.test.mjs checks it).
 *
 * The same entries, in the same order, as the native menu DuoScreen had and still falls back to (src-tauri/src/tray.rs
 * `rows`), in the family's skeleton (PulseTray's menu):
 *   [Güncelle · vX  ·  --]  ·  Göster / Gizle  ·  [Paylaşımı Başlat / Durdur | Görüntüyü Yeniden Aç]  ·  [Dosya Gönder…]
 *   ·  Tema ▸  ·  --  ·  Çıkış
 * ("Dosya Gönder…" while the running session moves files: a tray icon is no drop target, so the files are chosen.)
 * The theme list (Sistem, Koyu, Açık) opens in place: this menu is a small page of its own, not a native menu with
 * sub-menus.
 */
import type { Key } from "./i18n";
import type { AppState, ThemeMode, TrayMenuState } from "./api";
import { THEME_MODES } from "./prefs";
import { sessionActive } from "./options";

/** The global shortcut, shown next to what it does (tray.rs HOTKEY). */
export const HOTKEY = "Ctrl+Alt+D";

export type MenuAction = "update" | "show" | "hide" | "share" | "stream" | "files" | "theme" | `theme:${ThemeMode}` | "quit";

/** The colour an entry's icon has (a CSS variable of app.css), as in the family's menus. */
export type Tone = "ok" | "accent" | "accent-2" | "warn" | "bad";

export type MenuRow =
  | { kind: "sep" }
  | {
      kind: "item";
      id: MenuAction;
      icon: string;
      key: Key;
      /** The update entry: the version that goes into its label ("Güncelle · v1.2.3"). */
      version?: string;
      /** The shortcut shown at the right ("Ctrl+Alt+D"). */
      keys?: string;
      /** Highlighted (the update entry). */
      strong?: boolean;
      /** The theme in use. */
      check?: boolean;
      danger?: boolean;
      /** Shown but not usable now ("Görüntüyü Yeniden Aç" while the picture is open). */
      disabled?: boolean;
      tone?: Tone;
      /** The Theme row: a click opens / closes the list instead of choosing something. */
      expandable?: boolean;
      expanded?: boolean;
      /** One of the theme choices under the Theme row. */
      sub?: boolean;
    };

const THEME_KEY: Record<ThemeMode, Key> = { system: "themeSystem", dark: "themeDark", light: "themeLight" };
const THEME_ICON: Record<ThemeMode, string> = { system: "monitor", dark: "moon", light: "sun" };

export function menuRows(s: TrayMenuState, themeOpen: boolean): MenuRow[] {
  const rows: MenuRow[] = [];
  if (s.offer) {
    rows.push({ kind: "item", id: "update", icon: "update", key: "menuUpdate", version: s.offer, strong: true, tone: "ok" });
    rows.push({ kind: "sep" });
  }
  rows.push(
    s.windowVisible
      ? { kind: "item", id: "hide", icon: "panel", key: "menuHide", tone: "accent-2" }
      : { kind: "item", id: "show", icon: "panel", key: "menuShow", tone: "accent-2" },
  );
  const keys = s.hotkey ? HOTKEY : undefined;
  if (s.role === "sender") {
    rows.push(
      s.sharing
        ? { kind: "item", id: "share", icon: "stop", key: "stopSharing", keys, tone: "warn" }
        : { kind: "item", id: "share", icon: "play", key: "startSharing", keys, tone: "accent" },
    );
  } else if (s.role === "receiver") {
    rows.push({ kind: "item", id: "stream", icon: "expand", key: "reopenStream", keys, tone: "accent", disabled: !s.streamHidden });
  }
  if (s.files) rows.push({ kind: "item", id: "files", icon: "send", key: "menuFiles", tone: "accent-2" });
  rows.push({ kind: "item", id: "theme", icon: "contrast", key: "theme", expandable: true, expanded: themeOpen });
  if (themeOpen) {
    for (const mode of THEME_MODES) {
      rows.push({ kind: "item", id: `theme:${mode}`, icon: THEME_ICON[mode], key: THEME_KEY[mode], check: s.theme === mode, sub: true });
    }
  }
  rows.push({ kind: "sep" });
  rows.push({ kind: "item", id: "quit", icon: "power", key: "menuQuit", danger: true, tone: "bad" });
  return rows;
}

/**
 * The menu's state from the app state, the way the backend builds it (tray.rs `menu_state`). The backend sends it
 * ready made; this copy feeds the mock (screenshots) and the tests.
 */
export function menuStateFrom(app: AppState, windowVisible: boolean, offer: string | null): TrayMenuState {
  const role = app.settings.role === "sender" || app.settings.role === "receiver" ? app.settings.role : "none";
  return {
    windowVisible,
    role,
    sharing: role === "sender" && sessionActive(app.session),
    streamHidden: role === "receiver" && app.session.streamHidden === true,
    hotkey: app.hotkeyActive === true,
    files: role !== "none" && app.session.files === true && (app.session.phase === "streaming" || app.session.phase === "paused"),
    offer: offer || null,
    theme: app.settings.theme,
    style: app.settings.style === "glass" ? "glass" : "neumorphic",
    lang: app.settings.lang,
  };
}
