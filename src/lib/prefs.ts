/**
 * Small pure rules behind the settings (theme order, language choice, design, colour). Kept apart from the Svelte
 * store so that tests/ can run them with plain `node --test`. Same rules and labels as the family's other apps.
 */
import type { Lang } from "./i18n";
import type { Accent, Design, LangPref, ThemeMode } from "./api";
import { DEFAULT_ACCENT, DEFAULT_DESIGN } from "./app";

/** The theme choices, in the order every app of the family lists them: System, Dark, Light. */
export const THEME_MODES: readonly ThemeMode[] = ["system", "dark", "light"];

/** The design choices, the app's own look first (app.ts): Neumorfik, Cam (Lumina: the other way round). */
export const DESIGNS: readonly Design[] = DEFAULT_DESIGN === "glass" ? ["glass", "neumorphic"] : ["neumorphic", "glass"];

/** "auto" follows the system language, "tr" / "en" are fixed. */
export const LANG_PREFS: readonly LangPref[] = ["auto", "tr", "en"];

/**
 * The ten colours of the 1.x apps, in their order. `accent` is the colour of marks and fills, `fill` a button's face
 * and `onFill` the text on it, `text` the colour as text on the page. The text and fill shades are the 1.x colours
 * moved just far enough in lightness to reach 4.6:1 on every surface of the theme in both designs (WCAG AA;
 * tests/glass.test.mjs measures them), so the colour stays recognisable.
 */
export interface AccentShades {
  accent: string;
  fill: string;
  onFill: string;
  text: string;
}
export const ACCENTS: Record<Accent, { light: AccentShades; dark: AccentShades }> = {
  cyan: {
    light: { accent: "#00acc1", fill: "#00acc1", onFill: "#141414", text: "#00616a" },
    dark: { accent: "#4dd0e1", fill: "#4dd0e1", onFill: "#141414", text: "#4dd0e1" },
  },
  blue: {
    light: { accent: "#2196f3", fill: "#2196f3", onFill: "#141414", text: "#13589d" },
    dark: { accent: "#42a5f5", fill: "#42a5f5", onFill: "#141414", text: "#86c5f9" },
  },
  teal: {
    light: { accent: "#00897b", fill: "#008476", onFill: "#ffffff", text: "#006357" },
    dark: { accent: "#4db6ac", fill: "#4db6ac", onFill: "#141414", text: "#83ccc5" },
  },
  indigo: {
    light: { accent: "#3f51b5", fill: "#3f51b5", onFill: "#ffffff", text: "#303f9f" },
    dark: { accent: "#7986cb", fill: "#7986cb", onFill: "#141414", text: "#b7bee3" },
  },
  violet: {
    light: { accent: "#7c4dff", fill: "#7c4dff", onFill: "#ffffff", text: "#580dff" },
    dark: { accent: "#b388ff", fill: "#b388ff", onFill: "#141414", text: "#ceb3ff" },
  },
  rose: {
    light: { accent: "#e91e63", fill: "#e2165b", onFill: "#ffffff", text: "#a9154f" },
    dark: { accent: "#f06292", fill: "#f06292", onFill: "#141414", text: "#f7a9c3" },
  },
  orange: {
    light: { accent: "#fb8c00", fill: "#fb8c00", onFill: "#141414", text: "#8f4100" },
    dark: { accent: "#ffb74d", fill: "#ffb74d", onFill: "#141414", text: "#ffb74d" },
  },
  red: {
    light: { accent: "#e53935", fill: "#e22521", onFill: "#ffffff", text: "#a72222" },
    dark: { accent: "#ef5350", fill: "#ef5350", onFill: "#141414", text: "#f7abaa" },
  },
  green: {
    light: { accent: "#43a047", fill: "#43a047", onFill: "#141414", text: "#256428" },
    dark: { accent: "#66bb6a", fill: "#66bb6a", onFill: "#141414", text: "#90ce93" },
  },
  yellow: {
    light: { accent: "#f9a825", fill: "#f9a825", onFill: "#141414", text: "#8a4406" },
    dark: { accent: "#fdd835", fill: "#fdd835", onFill: "#141414", text: "#fdd835" },
  },
};
export const ACCENT_ORDER = Object.keys(ACCENTS) as Accent[];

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

/** The design shown: anything unknown (missing, from an older or newer version) is the app's own look. */
export function resolveDesign(design: unknown): Design {
  return design === "glass" || design === "neumorphic" ? design : DEFAULT_DESIGN;
}

/** The colour shown: an unknown name (from a newer version) is the app's default. */
export function resolveAccent(accent: unknown): Accent {
  return typeof accent === "string" && accent in ACCENTS ? (accent as Accent) : DEFAULT_ACCENT;
}

/**
 * Puts theme, design and colour on the page: `data-theme`, `data-style="glass"` (glass.css keys on it; Neumorfik has
 * no attribute, so not a single glass rule applies) and the colour's CSS variables on <html>.
 */
export function applyLook(
  root: { dataset: DOMStringMap; style: { setProperty(name: string, value: string): void } },
  theme: "dark" | "light",
  design: Design,
  accent: Accent,
): void {
  root.dataset.theme = theme;
  if (design === "glass") root.dataset.style = "glass";
  else delete root.dataset.style;
  const s = ACCENTS[resolveAccent(accent)][theme];
  root.style.setProperty("--accent", s.accent);
  root.style.setProperty("--accent-fill", s.fill);
  root.style.setProperty("--on-accent", s.onFill);
  root.style.setProperty("--accent-text", s.text);
}
