/**
 * The UI's copy of the backend state. The backend owns everything (settings file, pairing, sessions); the UI shows
 * the last AppState it got and sends changes back. Settings are applied at once on screen and saved a moment later
 * (debounced, like PulseTray): only the changed fields are sent, and until the backend has answered for them the
 * states that arrive do not overwrite them (every other field follows the backend at once, e.g. "Açılışta Başlat"
 * switched while a theme change waits to be saved).
 */
import type { Accent, AppState, Design, Settings } from "./api";
import type { Lang } from "./i18n";
import { call, onState, type Command } from "./backend";
import { detectSystemLang, resolveAccent, resolveDesign, resolveLang, resolveTheme } from "./prefs";

export type View = "main" | "settings";
export type Section = "general" | "display" | "network" | "advanced" | "update" | "about";
export const SECTIONS: readonly Section[] = ["general", "display", "network", "advanced", "update", "about"];

const SAVE_DELAY_MS = 350;

class Store {
  app = $state<AppState | null>(null);
  /** The settings as shown (may be ahead of `app.settings` while a save is pending). */
  settings = $state<Settings | null>(null);
  systemDark = $state(false);
  systemLang: Lang = detectSystemLang(typeof navigator !== "undefined" ? navigator.language : "");
  view = $state<View>("main");
  /** The setup wizard is open (by itself on the first run, or from Settings > General). */
  wizard = $state(false);
  section = $state<Section>("general");
  /** Ticks once a second: countdowns and durations follow it. */
  now = $state(Date.now());
  /** The last command failed (shown as a short line, the backend's own state stays as it was). */
  lastError = $state("");

  lang = $derived<Lang>(resolveLang(this.settings?.lang ?? "auto", this.systemLang));
  theme = $derived<"dark" | "light">(resolveTheme(this.settings?.theme ?? "system", this.systemDark));
  design = $derived<Design>(resolveDesign(this.settings?.style));
  accent = $derived<Accent>(resolveAccent(this.settings?.accent));

  #saveTimer: ReturnType<typeof setTimeout> | null = null;
  /** Changed, not sent yet. */
  #pending: Partial<Settings> = {};
  /** Sent, the backend has not answered yet. */
  #sending: Partial<Settings> = {};

  async init(): Promise<void> {
    if (typeof window !== "undefined" && window.matchMedia) {
      const mq = window.matchMedia("(prefers-color-scheme: dark)");
      this.systemDark = mq.matches;
      mq.addEventListener("change", (e) => (this.systemDark = e.matches));
    }
    setInterval(() => (this.now = Date.now()), 1000);
    await onState((s) => this.apply(s));
    try {
      this.apply(await call("get_state"));
    } catch (e) {
      this.lastError = String(e);
    }
  }

  apply(s: AppState): void {
    this.app = s;
    this.settings = { ...s.settings, ...this.#sending, ...this.#pending };
  }

  /** Change settings: shown at once, saved after a short pause (typing in a field saves once). */
  update(patch: Partial<Settings>): void {
    if (!this.settings) return;
    this.settings = { ...this.settings, ...patch };
    this.#pending = { ...this.#pending, ...patch };
    if (this.#saveTimer !== null) clearTimeout(this.#saveTimer);
    this.#saveTimer = setTimeout(() => void this.flush(), SAVE_DELAY_MS);
  }

  /** Save what is pending now (also when leaving Settings). */
  async flush(): Promise<void> {
    if (this.#saveTimer !== null) clearTimeout(this.#saveTimer);
    this.#saveTimer = null;
    const sent = this.#pending;
    if (!this.settings || Object.keys(sent).length === 0) return;
    this.#pending = {};
    this.#sending = { ...this.#sending, ...sent };
    let answer: AppState | null = null;
    try {
      answer = await call<AppState>("save_settings", { settings: sent });
      this.lastError = "";
    } catch (e) {
      this.lastError = String(e);
    }
    // answered (or refused): from now on these fields follow the backend, unless they were changed again meanwhile
    for (const k of Object.keys(sent) as (keyof Settings)[]) {
      if (this.#sending[k] === sent[k]) delete this.#sending[k];
    }
    if (answer && typeof answer === "object" && "settings" in answer) this.apply(answer);
    else if (this.app) this.apply(this.app);
  }

  /** Run a command that answers with the new state. */
  async run(cmd: Command, args?: Record<string, unknown>): Promise<void> {
    try {
      const s = await call<AppState | null>(cmd, args);
      if (s && typeof s === "object" && "settings" in s) this.apply(s);
      this.lastError = "";
    } catch (e) {
      this.lastError = String(e);
    }
  }

  /** Window commands answer with nothing. */
  async win(cmd: "window_minimize" | "window_toggle_maximize" | "window_hide" | "window_start_drag" | "quit_app"): Promise<void> {
    try {
      await call(cmd);
    } catch {
      /* the window commands are best effort */
    }
  }
}

export const store = new Store();
