import test from "node:test";
import assert from "node:assert/strict";
import { readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { lib, read, shared } from "./load.mjs";

test("the browser's menu opens in text fields only", async () => {
  let heard;
  (await lib("pagekeys")).noBrowserMenu({ addEventListener: (name, f) => (assert.equal(name, "contextmenu"), (heard = f)) });
  const click = (target) => {
    let stopped = false;
    heard({ target, preventDefault: () => (stopped = true) });
    return stopped;
  };
  assert.equal(click({ closest: () => null }), true);
  assert.equal(click({ closest: (what) => (what.includes("contenteditable") ? {} : null) }), false);
  assert.equal(click(null), true);
  assert.match(read("src/routes/+page.svelte"), /noBrowserMenu\(\)/, "the main window asks for it");
});

test("no window is made with the browser's own keys (F5 would load the page again and forget what is being written)", () => {
  const own = readdirSync(fileURLToPath(new URL("../src-tauri/src", import.meta.url))).filter((f) => f.endsWith(".rs"));
  const sources = [...own.map((f) => [f, read(`src-tauri/src/${f}`)]), ...["tray", "toast"].map((f) => [f, shared(`app-shell/src/${f}.rs`)])];
  let made = 0;
  for (const [file, src] of sources) {
    const code = src.split(/#\[cfg\(test\)\]\r?\nmod \w+ \{/)[0]; // (the tests are at the end of a file)
    assert.doesNotMatch(code, /WebviewWindowBuilder::from_config\(/, `${file}: app_shell::window::make makes them`);
    for (const m of code.matchAll(/Webview(?:Window)?Builder::new\([\s\S]*?;/g)) assert.match(m[0], /\.browser_accelerator_keys\(cfg!\(debug_assertions\)\)/, file);
    made += [...code.matchAll(/window::make\(|Webview(?:Window)?Builder::new\(/g)].length;
  }
  assert.ok(made >= 3, `found ${made} windows`);
  // and a see-through one stays it when Windows draws the desktop anew
  assert.match(shared("app-shell/src/window.rs"), /pub fn make[\s\S]{0,200}cfg\.transparent[\s\S]{0,60}clear::keep_window/);
  assert.match(shared("app-shell/src/window.rs"), /WebviewWindowBuilder::from_config\(app, cfg\)\?\.browser_accelerator_keys\(cfg!\(debug_assertions\)\)/);
});
