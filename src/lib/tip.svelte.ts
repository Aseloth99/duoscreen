import type { Attachment } from "svelte/attachments";

/**
 * Tooltips drawn by the page (`{@attach tip(() => text)}`), not the browser's `title=`: WebView2 stopped showing title tooltips
 * in PulseTray (Nov 2026), so the family draws its own. One tooltip at a time, shown after a short hover.
 */
export const tipState = $state({ text: "", x: 0, y: 0, below: true, show: false });

let timer: ReturnType<typeof setTimeout> | null = null;

/** Where floating things may go: the window's own frame (its corners are round and a shadow is drawn around it). */
export function frame(): DOMRect {
  return document.querySelector(".main-window")?.getBoundingClientRect() ?? new DOMRect(0, 0, window.innerWidth, window.innerHeight);
}

function place(el: HTMLElement) {
  const r = el.getBoundingClientRect();
  tipState.x = r.left + r.width / 2;
  tipState.below = r.bottom + 60 < frame().bottom;
  tipState.y = Math.round(tipState.below ? r.bottom + 6 : r.top - 6);
}

/**
 * `{@attach tip(() => text)}`: the element shows `text` as its tooltip (and as its accessible description). The text
 * is read through a function, so a changing text updates in place (an open tooltip too) instead of re-attaching.
 */
export function tip(text: () => string | undefined): Attachment<HTMLElement> {
  return (el) => {
    let current = "";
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
    $effect(() => {
      current = text() ?? "";
      if (current) el.setAttribute("aria-description", current);
      else el.removeAttribute("aria-description");
      if (tipState.show && el.matches(":hover")) tipState.text = current;
    });
    return () => {
      leave();
      el.removeEventListener("mouseenter", enter);
      el.removeEventListener("mouseleave", leave);
      el.removeEventListener("mousedown", leave);
      el.removeEventListener("focus", enter);
      el.removeEventListener("blur", leave);
    };
  };
}
