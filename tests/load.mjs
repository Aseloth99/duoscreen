// Loads a TypeScript module of src/lib for a test (Node strips the types itself; see ts-resolve.mjs for the imports).
import { register } from "node:module";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

register("./ts-resolve.mjs", import.meta.url);

export const lib = (name) => import(new URL(`../src/lib/${name}.ts`, import.meta.url).href);
export const read = (rel) => readFileSync(fileURLToPath(new URL(`../${rel}`, import.meta.url)), "utf8");

/** Where the packages the apps share are: Ortak/ here, crates/ in the public repository. */
const sharedAt = (rel) => {
  const [here, there] = [`../../Ortak/${rel}`, `../crates/${rel}`].map((r) => fileURLToPath(new URL(r, import.meta.url)));
  return existsSync(there) ? there : here;
};
/** A Rust file of a shared package ("app-shell/src/tray.rs"). */
export const shared = (rel) => readFileSync(sharedAt(rel), "utf8");

/** Every event the app's Rust side sends ("fk://state"): its own, written out, and the shared package's, which puts the
 * app's prefix in front (`app_kit::app().event("toast")`). */
export function sentEvents(prefix) {
  const own = readdirSync(fileURLToPath(new URL("../src-tauri/src", import.meta.url))).filter((f) => f.endsWith(".rs"));
  const out = new Set();
  for (const src of own.map((f) => read(`src-tauri/src/${f}`))) {
    for (const m of src.matchAll(/"(\w+:\/\/[\w-]+)"/g)) out.add(m[1]);
    for (const m of src.matchAll(/\bevent\("([\w-]+)"\)/g)) out.add(`${prefix}://${m[1]}`);
  }
  for (const f of readdirSync(sharedAt("app-shell/src")).filter((f) => f.endsWith(".rs"))) {
    for (const m of shared(`app-shell/src/${f}`).split("#[cfg(test)]")[0].matchAll(/\bevent\("([\w-]+)"\)/g)) out.add(`${prefix}://${m[1]}`);
  }
  return out;
}

/** The ids of the tray menu's rows as tray.rs `rows` lists them, with an update on offer and the window open (the first
 * rows, "Ayarlar" and "Çıkış" are the shared package's). */
export function rustRows() {
  const rust = read("src-tauri/src/tray.rs");
  const at = rust.indexOf("fn rows(");
  const body = rust.slice(at, rust.indexOf("\n}\n", at));
  return [...body.matchAll(/(first_rows)\(|Row::(Sep|Theme|settings|quit)\b|Row::(?:item|with_keys)\("(\w+)"/g)].flatMap((m) =>
    m[1] ? ["update", "--", "hide"] : m[2] ? [{ Sep: "--", Theme: "theme" }[m[2]] ?? m[2]] : [m[3]],
  );
}
