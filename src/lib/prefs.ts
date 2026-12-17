/**
 * Small pure rules behind the settings (theme order, language choice). Kept apart from the Svelte store so that
 * tests/ can run them with plain `node --test`. Same rules and labels as PulseTray (the family's shared look).
 */
import type { Lang } from "./i18n";
import type { LangPref, StyleMode, ThemeMode } from "./api";

/** The theme choices, in the order every app of the family lists them: System, Dark, Light. */
export const THEME_MODES: readonly ThemeMode[] = ["system", "dark", "light"];

/** The design choices, as PulseTray lists them: Neumorfik (default), Cam. */
export const STYLE_MODES: readonly StyleMode[] = ["neumorphic", "glass"];

/** "auto" follows the system language, "tr" / "en" are fixed. */
export const LANG_PREFS: readonly LangPref[] = ["auto", "tr", "en"];

const LANGUAGE_NAMES: Record<Lang, string> = { tr: "Türkçe", en: "English" };
const LANGUAGE_CODES: Record<Lang, string> = { tr: "TR", en: "US" };

/** The language the system is set to: Turkish, or English for everything else. */
export function detectSystemLang(navigatorLanguage: string | null | undefined): Lang {
  return (navigatorLanguage ?? "").toLowerCase().startsWith("tr") ? "tr" : "en";
}

/** The language the UI is actually shown in. */
export function resolveLang(pref: LangPref, system: Lang): Lang {
  return pref === "auto" ? system : pref;
}

/** "TR · Türkçe" / "US · English". */
export function languageLabel(code: Lang): string {
  return `${LANGUAGE_CODES[code]} · ${LANGUAGE_NAMES[code]}`;
}

/** The label of a language choice: fixed languages by their own name, the automatic one as
 *  "Otomatik (Sistem - TR · Türkçe)" (the base text ends with ")" and the detected language goes in front of it). */
export function langChoiceLabel(pref: LangPref, autoBase: string, system: Lang): string {
  if (pref !== "auto") return languageLabel(pref);
  const detected = languageLabel(system);
  return autoBase.endsWith(")") ? `${autoBase.slice(0, -1)} - ${detected})` : `${autoBase} - ${detected}`;
}

/** The theme actually shown: "system" follows the system's light/dark setting. */
export function resolveTheme(mode: ThemeMode, systemDark: boolean): "dark" | "light" {
  return mode === "system" ? (systemDark ? "dark" : "light") : mode;
}

/** The title-bar sun / moon button flips between light and dark (from whatever is shown now). */
export function toggledTheme(shown: "dark" | "light"): ThemeMode {
  return shown === "dark" ? "light" : "dark";
}

/** The design shown: anything but "glass" (missing, unknown, from an older or newer version) is Neumorfik. */
export function resolveStyle(style: unknown): StyleMode {
  return style === "glass" ? "glass" : "neumorphic";
}

/**
 * Puts the design on the page: `data-style="glass"` on <html> (glass.css keys on it); Neumorfik is app.css alone, so
 * it has no attribute and not a single glass rule applies. Like PulseTray's applyStyle.
 */
export function applyStyle(root: { dataset: DOMStringMap }, style: StyleMode): void {
  if (style === "glass") root.dataset.style = "glass";
  else delete root.dataset.style;
}
