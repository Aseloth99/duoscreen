/** The browser's own menu (Back, Reload, Save as, Print) has nothing for an app's window. Text fields keep theirs, for
 *  copy and paste. The browser's keys (F5, Ctrl+R, Ctrl+P ...) are switched off in Rust: app_shell::window::no_browser_keys. */
export function noBrowserMenu(on: Pick<Window, "addEventListener"> = window): void {
  on.addEventListener("contextmenu", (e) => {
    if (!(e.target as Element | null)?.closest?.("input, textarea, [contenteditable]")) e.preventDefault();
  });
}

/** The mouse's back button (and a keyboard's Back key) does what the page's own back arrow does: it presses the button that
 *  carries `data-back`. An open menu, list or dialog closes first, as with Esc. Without either nothing happens: the window
 *  itself is never left or closed by it. */
export function mouseBack(on: Pick<Window, "addEventListener"> = window, doc: Document = document): void {
  const back = () => {
    if (doc.querySelector('[role="dialog"], [role="menu"], [aria-haspopup][aria-expanded="true"]')) {
      (doc.activeElement ?? doc.body).dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    } else doc.querySelector<HTMLElement>("[data-back]")?.click();
  };
  // (the browser would go back in its own history)
  for (const name of ["mousedown", "mouseup", "auxclick"] as const) {
    on.addEventListener(name, (e) => {
      if (e.button !== 3 && e.button !== 4) return;
      e.preventDefault();
      if (name === "mouseup" && e.button === 3) back();
    });
  }
  on.addEventListener("keydown", (e) => {
    if (e.key !== "BrowserBack" && e.key !== "BrowserForward") return;
    e.preventDefault();
    if (e.key === "BrowserBack" && !e.repeat) back();
  });
}
