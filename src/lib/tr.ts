import { t, fill, isKey, type Key } from "./i18n";
import * as F from "./format";
import { store } from "./store.svelte";

/** Translate in the language shown now (reactive inside components). */
export const tr = (key: Key): string => t(store.lang, key);

/** Translate and fill placeholders: trf("pairingWith", { name }). */
export const trf = (key: Key, vars: Record<string, string | number>): string => fill(t(store.lang, key), vars);

/** A key the backend sent (error, codec note): translated when known, else shown as it came. */
export const tx = (keyOrText: string): string => (keyOrText && isKey(keyOrText) ? t(store.lang, keyOrText) : keyOrText);

/** Percent with the language's sign position. */
export const pc = (v: number | string): string => F.pctText(v, store.lang);
export const loss = (v: number): string => F.lossPct(v, store.lang);
/** format.ts's numbers in the language shown now ("3,4 ms" / "3.4 ms"). */
export const ms = (v: number): string => F.ms(v, store.lang);
export const mbps = (v: number): string => F.mbps(v, store.lang);
