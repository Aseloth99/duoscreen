<script lang="ts">
  import { onMount } from "svelte";
  import "../../app.css";
  import "../../glass.css";
  import Icon from "#lib/Icon.svelte";
  import { call, onToast } from "#lib/backend.ts";
  import type { AppState } from "#lib/api.ts";
  import { t } from "#lib/i18n.ts";
  import { outcomeDetail, outcomeTitle } from "#lib/files.ts";
  import { applyStyle, detectSystemLang, resolveLang, resolveStyle, resolveTheme } from "#lib/prefs.ts";

  /**
   * "Dosya Aktarımı"'s notice ("3 dosya geldi — Klasörü Aç"): a small window of its own at the bottom right
   * (src-tauri/src/toast.rs makes it only when there is something to say and destroys it afterwards). It never takes
   * the focus and never opens a received file: the button opens the folder in Explorer.
   */
  const SHOW_MS = 8000;

  let app = $state<AppState | null>(null);
  let systemDark = $state(false);
  const systemLang = detectSystemLang(typeof navigator !== "undefined" ? navigator.language : "");
  const lang = $derived(resolveLang(app?.settings.lang ?? "auto", systemLang));
  const theme = $derived(resolveTheme(app?.settings.theme ?? "system", systemDark));
  const o = $derived(app?.files.last ?? null);

  $effect(() => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.lang = lang;
  });
  $effect(() => {
    applyStyle(document.documentElement, resolveStyle(app?.settings.style));
  });

  let timer: ReturnType<typeof setTimeout> | null = null;
  let hovered = false;
  const close = () => call<null>("toast_hide").catch(() => {});
  /** The notice goes by itself after a while, but not while the pointer is on it. */
  function arm() {
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => {
      if (hovered) arm();
      else void close();
    }, SHOW_MS);
  }
  async function load() {
    try {
      app = await call<AppState>("get_state");
    } catch {
      /* nothing to show */
    }
    arm();
  }
  async function openFolder() {
    await call<null>("open_received_folder").catch(() => {});
    void close();
  }

  onMount(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    systemDark = mq.matches;
    void load();
    const off = onToast(() => void load());
    return () => {
      if (timer !== null) clearTimeout(timer);
      void off.then((f) => f());
    };
  });
</script>

<svelte:window oncontextmenu={(e) => e.preventDefault()} />

{#if o && app}
  <div
    class="shell toast"
    class:bad={!o.ok}
    role="status"
    onmouseenter={() => (hovered = true)}
    onmouseleave={() => (hovered = false)}
  >
    <span class="ico"><Icon name={o.ok ? (o.incoming ? "download" : "check") : "warning"} size={20} /></span>
    <div class="txt">
      <b>{outcomeTitle(o, lang)}</b>
      <span class="hint">{outcomeDetail(o, "", lang)}</span>
      {#if o.incoming && o.ok}
        <button class="btn sm primary" onclick={openFolder}>
          <Icon name="folder" size={14} />
          {t(lang, "filesOpenFolder")}
        </button>
      {/if}
    </div>
    <button class="x" aria-label={t(lang, "close")} onclick={close}><Icon name="x" size={14} /></button>
  </div>
{/if}

<style>
  /* the window itself is transparent: only the card is painted */
  :global(html),
  :global(body) {
    background: transparent !important;
    overflow: hidden;
  }
  .toast {
    margin: 10px;
    height: calc(100vh - 20px);
    display: flex;
    gap: 12px;
    align-items: flex-start;
    padding: 12px 12px 12px 14px;
    background: var(--bg);
    border-radius: 16px;
    box-shadow:
      0 0 0 1px color-mix(in srgb, var(--lo) 45%, transparent),
      0 6px 18px rgba(0, 0, 0, 0.26);
    overflow: hidden;
  }
  :global(:root[data-style="glass"]) .toast {
    background: var(--g-menu);
    box-shadow:
      var(--g-shell-edge),
      0 6px 18px rgba(0, 0, 0, 0.26);
  }
  .ico {
    display: grid;
    flex: none;
    margin-top: 1px;
    color: var(--accent-text);
  }
  .bad .ico {
    color: var(--bad-text);
  }
  .txt {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .txt b {
    font-size: 13.5px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .txt .hint {
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .txt .btn {
    align-self: flex-start;
    margin-top: 4px;
  }
  .x {
    flex: none;
    display: grid;
    place-items: center;
    width: 24px;
    height: 24px;
    border-radius: 8px;
    background: transparent;
    color: var(--muted);
  }
  .x:hover {
    background: color-mix(in srgb, var(--text) 9%, transparent);
    color: var(--text);
  }
</style>
