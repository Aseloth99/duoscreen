/**
 * DEV ONLY (vite + mock, `?audit=1`): lists clipped text and horizontal overflow, for the headless-Edge layout check
 * (`--dump-dom` reads the result from <pre id="duo-audit">). Imported dynamically behind import.meta.env.DEV.
 */
export function runAudit(): void {
  const problems: string[] = [];
  const W = window.innerWidth;
  const label = (el: Element) => {
    const cls = typeof (el as HTMLElement).className === "string" ? (el as HTMLElement).className.split(" ")[0] : "";
    return `${el.tagName.toLowerCase()}${cls ? "." + cls : ""} "${(el.textContent ?? "").trim().slice(0, 40)}"`;
  };
  for (const el of Array.from(document.querySelectorAll<HTMLElement>("body *"))) {
    const cs = getComputedStyle(el);
    if (cs.display === "none" || cs.visibility === "hidden") continue;
    const r = el.getBoundingClientRect();
    if (r.width === 0 || r.height === 0) continue;
    if (r.right > W + 1 && cs.position !== "fixed") problems.push(`beyond-right ${Math.round(r.right - W)}px: ${label(el)}`);
    const clipsX = cs.overflowX === "hidden" || cs.textOverflow === "ellipsis";
    if (clipsX && el.scrollWidth > el.clientWidth + 1 && el.childElementCount === 0) problems.push(`clipped-x ${el.scrollWidth - el.clientWidth}px: ${label(el)}`);
    if (el.tagName === "BUTTON" && el.scrollWidth > el.clientWidth + 1) problems.push(`button-overflow ${el.scrollWidth - el.clientWidth}px: ${label(el)}`);
  }
  const main = document.querySelector("main");
  if (main && main.scrollWidth > main.clientWidth + 1) problems.push(`main scrolls sideways by ${main.scrollWidth - main.clientWidth}px`);
  const pre = document.createElement("pre");
  pre.id = "duo-audit";
  pre.style.display = "none";
  pre.textContent = JSON.stringify({ w: W, h: window.innerHeight, problems });
  document.body.appendChild(pre);
}
