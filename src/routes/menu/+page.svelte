<script lang="ts">
  import { onMount, tick } from "svelte";
  import "../../app.css";
  import "../../glass.css";
  import Icon from "#lib/Icon.svelte";
  import { call, onMenu } from "#lib/backend.ts";
  import type { TrayMenuState } from "#lib/api.ts";
  import { fill, t } from "#lib/i18n.ts";
  import { applyStyle, detectSystemLang, resolveLang, resolveStyle, resolveTheme } from "#lib/prefs.ts";
  import { menuRows, type MenuRow } from "#lib/traymenu.ts";

  /**
   * The tray icon's right-click menu. Windows' own menu can't follow the app's look, so Rust shows this small
   * transparent window at the pointer instead (`show_menu` in src-tauri/src/tray.rs), like PulseTray's. The window is
   * made once and kept hidden; every showing brings the state of that moment (role, session, theme, language).
   */
  const PAD = 12; // transparent frame around the card (room for its shadow); same number as MENU_PAD in tray.rs

  type Item = Extract<MenuRow, { kind: "item" }>;

  let ms = $state<TrayMenuState | null>(null);
  /** The Theme row's list (Sistem, Koyu, Açık) is open: in place, closed again every time the menu is shown. */
  let themeOpen = $state(false);
  let systemDark = $state(false);
  const systemLang = detectSystemLang(typeof navigator !== "undefined" ? navigator.language : "");

  const lang = $derived(resolveLang(ms?.lang ?? "auto", systemLang));
  const theme = $derived(resolveTheme(ms?.theme ?? "system", systemDark));
  // The order lives in src/lib/traymenu.ts (and is tested there).
  const rows: MenuRow[] = $derived(ms ? menuRows(ms, themeOpen) : []);
  const labelOf = (r: Item) => (r.version ? fill(t(lang, r.key), { v: r.version }) : t(lang, r.key));

  $effect(() => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.lang = lang;
  });
  $effect(() => {
    applyStyle(document.documentElement, resolveStyle(ms?.style));
  });

  /**
   * The web view remembers where the pointer last was inside it, so after the window is shown again the entry that
   * was under it then would look selected. Entries therefore only react once the pointer has really moved since the
   * menu opened.
   */
  let armed = $state(false);

  let shell = $state<HTMLElement>();
  /** Tells Rust how big the window must be: the card plus its transparent frame. */
  async function reportSize() {
    await tick();
    if (!shell) return;
    const box = shell.getBoundingClientRect();
    call<null>("tray_menu_size", { width: Math.ceil(box.width + 2 * PAD), height: Math.ceil(box.height + 2 * PAD) }).catch(() => {});
  }
  $effect(() => {
    void rows; // the entries (an update offer, the open theme list, the session's label) and
    void lang; // the language change the card's size
    void reportSize();
  });

  /** Back to a fresh menu: theme list closed, nothing selected, the pointer must move before anything lights up. */
  function reset() {
    themeOpen = false;
    armed = false;
    (document.activeElement as HTMLElement | null)?.blur?.();
  }

  /** The Theme row opens / closes its list; every other row asks Rust to do it (which also closes the menu). */
  function choose(r: Item) {
    if (r.disabled) return;
    if (r.expandable) {
      themeOpen = !themeOpen;
      return;
    }
    call<null>("tray_menu_action", { id: r.id }).catch(() => {});
  }
  const dismiss = () => call<null>("tray_menu_hide").catch(() => {});

  const items = () => [...document.querySelectorAll<HTMLButtonElement>(".item:not(:disabled)")];

  /** Like a native menu: arrow keys walk through the entries (Right / Left open and close the theme list), Home / End
   * jump, Enter chooses (the focused button's own behaviour), Escape closes. */
  async function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      return void dismiss();
    }
    const id = (document.activeElement as HTMLElement | null)?.dataset.id ?? "";
    if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
      if (id === "theme") {
        e.preventDefault();
        themeOpen = e.key === "ArrowRight";
      } else if (e.key === "ArrowLeft" && id.startsWith("theme:")) {
        e.preventDefault();
        themeOpen = false;
        await tick();
        document.querySelector<HTMLButtonElement>('.item[data-id="theme"]')?.focus();
      }
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
    e.preventDefault();
    const list = items();
    if (list.length === 0) return;
    const at = list.indexOf(document.activeElement as HTMLButtonElement);
    let next: number;
    if (e.key === "Home") next = 0;
    else if (e.key === "End") next = list.length - 1;
    else if (at < 0) next = e.key === "ArrowDown" ? 0 : list.length - 1;
    else next = (at + (e.key === "ArrowDown" ? 1 : -1) + list.length) % list.length;
    list[next]?.focus();
  }

  /** A click on the transparent frame is a click "outside": the menu closes. */
  function onDown(e: MouseEvent) {
    if (!(e.target as HTMLElement | null)?.closest(".shell")) void dismiss();
  }

  onMount(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    systemDark = mq.matches;
    const onMq = (e: MediaQueryListEvent) => (systemDark = e.matches);
    mq.addEventListener("change", onMq);
    // Dev only (vite + mock, for screenshots): the theme list open, an entry selected.
    const q = import.meta.env.DEV && !("__TAURI_INTERNALS__" in window) ? new URLSearchParams(window.location.search) : null;
    call<TrayMenuState | null>("tray_menu_state")
      .then(async (s) => {
        if (s) ms = s;
        if (q?.get("open") === "theme") themeOpen = true;
        const sel = q?.get("select");
        if (sel) {
          await tick();
          document.querySelector<HTMLButtonElement>(`.item[data-id="${CSS.escape(sel)}"]`)?.focus();
        }
      })
      .catch(() => {});
    const off = onMenu((s, shown) => {
      ms = s;
      if (shown) {
        reset();
        systemDark = mq.matches;
      }
    });
    // Hidden by Rust (focus elsewhere, a choice): start fresh already now, so the next showing never flashes the old one.
    const onBlur = () => reset();
    window.addEventListener("blur", onBlur);
    return () => {
      mq.removeEventListener("change", onMq);
      window.removeEventListener("blur", onBlur);
      void off.then((f) => f());
    };
  });
</script>

<svelte:window
  onkeydown={onKey}
  onmousedown={onDown}
  onmousemove={() => (armed = true)}
  oncontextmenu={(e) => e.preventDefault()}
/>

{#if ms}
  <div class="shell" class:armed role="menu" bind:this={shell}>
    {#each rows as r, i (r.kind === "sep" ? `sep${i}` : r.id)}
      {#if r.kind === "sep"}
        <div class="sep" role="separator"></div>
      {:else}
        <button
          class="item"
          class:danger={r.danger}
          class:strong={r.strong}
          class:sub={r.sub}
          class:open={r.expanded}
          class:toned={r.tone !== undefined}
          style={r.tone ? `--tone: var(--${r.tone})` : undefined}
          data-id={r.id}
          disabled={r.disabled}
          role={r.sub ? "menuitemradio" : "menuitem"}
          aria-checked={r.sub ? r.check === true : undefined}
          aria-haspopup={r.expandable ? "menu" : undefined}
          aria-expanded={r.expandable ? r.expanded === true : undefined}
          aria-keyshortcuts={r.keys}
          onclick={() => choose(r)}
        >
          <Icon name={r.icon} size={r.sub ? 14 : 16} />
          <span class="label">{labelOf(r)}</span>
          {#if r.keys}<span class="keys">{r.keys}</span>{/if}
          {#if r.check}<span class="check"><Icon name="check" size={14} /></span>{/if}
          {#if r.expandable}<span class="chev"><Icon name="next" size={14} /></span>{/if}
        </button>
      {/if}
    {/each}
  </div>
{/if}

<style>
  /* the window itself is transparent: only the card is painted (the glass design paints the page otherwise) */
  :global(html),
  :global(body) {
    background: transparent !important;
  }
  .shell {
    margin: 12px; /* PAD */
    /* As wide as its longest entry (a long "Güncelle · v10.12.3" must not be cut), never narrower than the usual card. */
    width: max-content;
    min-width: 180px;
    max-width: 340px;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    background: var(--bg);
    border-radius: 16px;
    box-shadow:
      0 0 0 1px color-mix(in srgb, var(--lo) 45%, transparent),
      0 6px 20px rgba(0, 0, 0, 0.28);
  }
  .item {
    pointer-events: none;
    display: flex;
    align-items: center;
    gap: 10px;
    height: 34px;
    padding: 0 10px;
    border-radius: 10px;
    background: transparent;
    font-size: 13px;
    text-align: left;
    transition: background 0.12s;
  }
  .shell.armed .item:not(:disabled) {
    pointer-events: auto;
  }
  .label {
    flex: 1;
    white-space: nowrap;
  }
  /* the shortcut, at the right like in a native menu */
  .keys {
    margin-left: 14px;
    font-size: 11.5px;
    color: var(--muted);
    white-space: nowrap;
  }
  .item.strong {
    font-weight: 700;
    color: var(--accent-text);
    background: color-mix(in srgb, var(--accent) 12%, transparent);
  }
  .check {
    display: grid;
    color: var(--accent-text);
  }
  .item .check :global(svg) {
    color: var(--accent-text);
  }
  /* the Theme row's list opens in place: its choices are indented under it */
  .item.sub {
    height: 30px;
    padding-left: 28px;
    font-size: 12.5px;
  }
  .chev {
    flex: none;
    display: grid;
    color: var(--muted);
    transition: transform 0.15s;
  }
  .item.open .chev {
    transform: rotate(90deg);
  }
  .item :global(svg) {
    flex: none;
    color: var(--muted);
    transition: color 0.12s;
  }
  .item:hover,
  .item:focus-visible {
    outline: none;
    background: color-mix(in srgb, var(--accent) 16%, transparent);
  }
  .item:hover :global(svg),
  .item:focus-visible :global(svg) {
    color: var(--accent-text);
  }
  .item.danger:hover,
  .item.danger:focus-visible {
    background: color-mix(in srgb, var(--bad) 16%, transparent);
  }
  .item.danger:hover :global(svg),
  .item.danger:focus-visible :global(svg) {
    color: var(--bad-text);
  }
  /* Coloured by meaning (traymenu.ts), also under the mouse; the Theme rows stay neutral. */
  .item.toned > :global(svg),
  .item.toned:hover > :global(svg),
  .item.toned:focus-visible > :global(svg) {
    color: var(--tone);
  }
  .item:active {
    box-shadow: var(--inset-sm);
  }
  /* shown but not usable now: like a greyed-out native entry */
  .item:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .sep {
    height: 1px;
    margin: 4px 8px;
    background: color-mix(in srgb, var(--lo) 55%, transparent);
  }
</style>
