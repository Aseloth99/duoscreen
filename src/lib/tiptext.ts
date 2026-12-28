/**
 * What a tooltip may say, and where it goes. A path or a command line has no spaces, so the browser never wraps it: it ran
 * out of the box and over the window's edge (seen with Python's long path, Dec 28 2026).
 */

/** No line of a tooltip is longer than this (a browser's command line has thousands of letters). */
const MOST = 500;

/** Long words may wrap after a slash or a backslash (a zero-width space), the CSS wraps the rest anywhere. */
export function tipText(text: string): string {
  const lines = text.split("\n").map((l) => (l.length > MOST ? `${l.slice(0, MOST).trimEnd()}…` : l));
  return lines.join("\n").replace(/\S{25,}/g, (word) => word.replace(/[\\/]+(?=[^\\/])/g, "$&\u200b"));
}

/** The top of a box of `height` for an element from `top` to `bottom`: below it, else above it, else inside the frame. */
export function tipTop(el: { top: number; bottom: number }, height: number, frame: { top: number; bottom: number }, gap: number, above = false): number {
  const under = el.bottom + gap;
  const over = el.top - gap - height;
  const fitsOver = over >= frame.top;
  if (above && fitsOver) return over;
  if (under + height <= frame.bottom) return under;
  return fitsOver ? over : Math.max(frame.top, frame.bottom - height);
}
