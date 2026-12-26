/** Decorations (class "living") rest while nobody is at the window. An animation without an end is drawn at the screen's
 *  full rate for as long as the window stands there: three fading rings cost 60 % of a processor core at 144 Hz, resting
 *  they cost nothing. The rule for it is in base.css (`:root[data-calm]`). */
export function calm(after = 12_000): void {
  const root = document.documentElement;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let last = -Infinity;
  const wake = () => {
    const now = performance.now();
    const resting = root.dataset.calm !== undefined;
    if (!resting && now - last < 1000) return; // pointer moves come by the hundred
    last = now;
    if (resting) delete root.dataset.calm;
    clearTimeout(timer);
    timer = setTimeout(() => (root.dataset.calm = ""), after);
  };
  for (const e of ["pointermove", "pointerdown", "wheel", "keydown", "focus"]) window.addEventListener(e, wake, { passive: true, capture: true });
  wake();
}
