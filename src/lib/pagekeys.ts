/** The browser's own menu (Back, Reload, Save as, Print) has nothing for an app's window. Text fields keep theirs, for
 *  copy and paste. The browser's keys (F5, Ctrl+R, Ctrl+P ...) are switched off in Rust: app_shell::window::no_browser_keys. */
export function noBrowserMenu(on: Pick<Window, "addEventListener"> = window): void {
  on.addEventListener("contextmenu", (e) => {
    if (!(e.target as Element | null)?.closest?.("input, textarea, [contenteditable]")) e.preventDefault();
  });
}
