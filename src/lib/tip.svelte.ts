/**
 * Tooltips drawn by the page (`use:tip={text}`), not the browser's `title=`: WebView2 stopped showing title tooltips
 * in PulseTray (Nov 2026), so the family draws its own. One tooltip at a time, shown after a short hover.
 */
export const tipState = $state({ text: "", x: 0, y: 0, below: true, show: false });

let timer: ReturnType<typeof setTimeout> | null = null;

function place(el: HTMLElement) {
  const r = el.getBoundingClientRect();
  // keep the (at most 300 px wide) bubble inside the window
  const half = Math.min(155, window.innerWidth / 2);
  tipState.x = Math.round(Math.min(Math.max(r.left + r.width / 2, half), window.innerWidth - half));
  tipState.below = r.bottom + 60 < window.innerHeight;
  tipState.y = Math.round(tipState.below ? r.bottom + 6 : r.top - 6);
}

export function tip(el: HTMLElement, text: string | undefined) {
  let current = text ?? "";
  const enter = () => {
    if (!current) return;
    if (timer) clearTimeout(timer);
    timer = setTimeout(() => {
      place(el);
      tipState.text = current;
      tipState.show = true;
    }, 380);
  };
  const leave = () => {
    if (timer) clearTimeout(timer);
    timer = null;
    tipState.show = false;
  };
  el.addEventListener("mouseenter", enter);
  el.addEventListener("mouseleave", leave);
  el.addEventListener("mousedown", leave);
  el.addEventListener("focus", enter);
  el.addEventListener("blur", leave);
  if (current) el.setAttribute("aria-description", current);
  return {
    update(next: string | undefined) {
      current = next ?? "";
      if (current) el.setAttribute("aria-description", current);
      else el.removeAttribute("aria-description");
      if (tipState.show && el.matches(":hover")) tipState.text = current;
    },
    destroy() {
      leave();
      el.removeEventListener("mouseenter", enter);
      el.removeEventListener("mouseleave", leave);
      el.removeEventListener("mousedown", leave);
      el.removeEventListener("focus", enter);
      el.removeEventListener("blur", leave);
    },
  };
}
