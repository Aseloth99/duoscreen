import { t, fill, isKey, type Key } from "./i18n";
import { lossPct, pctText } from "./format";
import { store } from "./store.svelte";

/** Translate in the language shown now (reactive inside components). */
export const tr = (key: Key): string => t(store.lang, key);

/** Translate and fill placeholders: trf("pairingWith", { name }). */
export const trf = (key: Key, vars: Record<string, string | number>): string => fill(t(store.lang, key), vars);

/** A key the backend sent (error, codec note): translated when known, else shown as it came. */
export const tx = (keyOrText: string): string => (keyOrText && isKey(keyOrText) ? t(store.lang, keyOrText) : keyOrText);

/** Percent with the language's sign position. */
export const pc = (v: number | string): string => pctText(v, store.lang);
export const loss = (v: number): string => lossPct(v, store.lang);
