/**
 * The rows every app's tray menu shares (traymenu.ts puts the app's own between them), like app-shell's tray.rs does for
 * the native menu: "Güncelle · vX" with its separator, Göster / Gizle, Ayarlar, Tema with its list, Çıkış.
 */
import type { Key } from "./i18n";
import type { ThemeMode } from "./api";
import { THEME_MODES } from "./prefs";

export type SharedAction = "update" | "show" | "hide" | "settings" | "theme" | `theme:${ThemeMode}` | "quit";

/** The colour an entry's icon has (a CSS variable of app.css), as in the family's menus. */
export type Tone = "ok" | "accent" | "accent-2" | "warn" | "bad";

/** `Own`: the ids of the app's own entries. */
export type Row<Own extends string = never> =
  | { kind: "sep" }
  | {
      kind: "item";
      id: SharedAction | Own;
      icon: string;
      key: Key;
      /** The update entry: the version that goes into its label ("Güncelle · v1.2.3"). */
      version?: string;
      /** The shortcut shown at the right ("Ctrl + Shift + Space"). */
      keys?: string;
      /** Highlighted (the update entry). */
      strong?: boolean;
      /** The theme in use. */
      check?: boolean;
      danger?: boolean;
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

export const SEP: Row = { kind: "sep" };

/** The menu's top: the update on offer with its own separator, then Göster / Gizle. */
export function firstRows(s: { offer: string | null; windowVisible: boolean }): Row[] {
  const rows: Row[] = s.offer ? [{ kind: "item", id: "update", icon: "update", key: "menuUpdate", version: s.offer, strong: true, tone: "ok" }, SEP] : [];
  rows.push(
    s.windowVisible
      ? { kind: "item", id: "hide", icon: "panel", key: "menuHide", tone: "accent-2" }
      : { kind: "item", id: "show", icon: "panel", key: "menuShow", tone: "accent-2" },
  );
  return rows;
}

/** "Ayarlar" with the words the app has for it (not every app has this entry). */
export const settingsRow = (key: Key): Row => ({ kind: "item", id: "settings", icon: "gear", key, tone: "accent-2" });

/** "Tema", and its three choices when the list is open (it opens in place: the menu is a page, not a native menu). */
export function themeRows(theme: string, open: boolean): Row[] {
  const rows: Row[] = [{ kind: "item", id: "theme", icon: "contrast", key: "theme", expandable: true, expanded: open }];
  if (open) for (const mode of THEME_MODES) rows.push({ kind: "item", id: `theme:${mode}`, icon: THEME_ICON[mode], key: THEME_KEY[mode], check: theme === mode, sub: true });
  return rows;
}

export const quitRow: Row = { kind: "item", id: "quit", icon: "power", key: "menuQuit", danger: true, tone: "bad" };
