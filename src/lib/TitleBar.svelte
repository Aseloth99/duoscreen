<script lang="ts">
  /**
   * The frameless window's own title bar: drag area, the pending-update indicator, theme button, Settings / Back,
   * minimize, maximize, hide to tray. The indicator ("↑ Güncelle · vX", or "Güncelleme Bekliyor · vX" while a sharing session
   * holds a downloaded update back) opens Settings > Updates; nothing is installed by the click itself.
   * On the extra display, while its full-screen picture is closed (Esc) and the user is elsewhere than the main page
   * (Settings, the wizard), "Görüntüyü Yeniden Aç" sits here too: the picture comes back only when asked for.
   */
  import Icon from "./Icon.svelte";
  import { tip } from "./tip.svelte";
  import { tr, trf } from "./tr";
  import { store } from "./store.svelte";
  import { toggledTheme } from "./prefs";
  import { update } from "./update.svelte";
  import { indicator } from "./updates";
  import { pictureClosedElsewhere } from "./options";

  let { title = "", onBack = null }: { title?: string; onBack?: (() => void) | null } = $props();

  /** A press on the empty part of the bar moves the window (the backend starts the OS move loop). */
  function drag(e: MouseEvent) {
    if (e.button !== 0 || e.detail > 1 || (e.target as HTMLElement).closest("button, input")) return;
    void store.win("window_start_drag");
  }
  function maximize(e: MouseEvent) {
    if ((e.target as HTMLElement).closest("button, input")) return;
    void store.win("window_toggle_maximize");
  }
  function flipTheme() {
    store.update({ theme: toggledTheme(store.theme) });
  }
  const showSettings = $derived(!store.app?.firstRun);
  /** Hidden on the welcome screen and on Settings > Updates itself (the card says it all there). */
  const pill = $derived(showSettings && !(store.view === "settings" && store.section === "update") ? indicator(update.status) : null);
  /** The picture is closed (Esc) and the main page with its big button is not on screen. */
  const reopen = $derived(pictureClosedElsewhere(store.app, store.view, store.wizard));
  function openUpdate() {
    store.view = "settings";
    store.section = "update";
  }
</script>

<header class="bar" onmousedown={drag} ondblclick={maximize} role="presentation">
  {#if onBack}
    <button class="icon-btn" {@attach tip(() => tr("back"))} aria-label={tr("back")} data-back onclick={onBack}>
      <Icon name="back" />
    </button>
    <h1 class="title">{title}</h1>
  {:else}
    <div class="brand">
      <span class="logo" aria-hidden="true"><i></i><i></i></span>
      <h1>{tr("appName")}</h1>
    </div>
  {/if}
  <div class="spacer"></div>
  {#if reopen}
    <button class="pill" {@attach tip(() => tr("hiddenHint"))} onclick={() => store.run("show_stream")}>
      <Icon name="expand" size={14} />
      <span>{tr("reopenStream")}</span>
    </button>
  {/if}
  {#if pill}
    {@const waiting = pill.key === "updatePendingPill"}
    <button class="pill" class:waiting {@attach tip(() => waiting ? tr("updatePendingTip") : tr("updateTip"))} onclick={openUpdate}>
      <Icon name={waiting ? "clock" : "download"} size={14} />
      <span>{trf(pill.key, { v: pill.version })}</span>
    </button>
  {/if}
  <button class="icon-btn" {@attach tip(() => tr("themeToggle"))} aria-label={tr("themeToggle")} onclick={flipTheme}>
    <Icon name={store.theme === "dark" ? "sun" : "moon"} />
  </button>
  {#if !onBack && showSettings}
    <button class="icon-btn" {@attach tip(() => tr("settings"))} aria-label={tr("settings")} onclick={() => (store.view = "settings")}>
      <Icon name="gear" />
    </button>
  {/if}
  <div class="win">
    <button class="win-btn" {@attach tip(() => tr("minimize"))} aria-label={tr("minimize")} onclick={() => store.win("window_minimize")}>
      <Icon name="minus" size={15} />
    </button>
    <button class="win-btn" {@attach tip(() => tr("maximize"))} aria-label={tr("maximize")} onclick={() => store.win("window_toggle_maximize")}>
      <Icon name="square" size={13} />
    </button>
    <button class="win-btn close" {@attach tip(() => tr("hideToTray"))} aria-label={tr("hideToTray")} onclick={() => store.win("window_hide")}>
      <Icon name="x" size={15} />
    </button>
  </div>
</header>

<style>
  .bar {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 12px 12px 8px 18px;
    flex: none;
    min-width: 0;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
  }
  /* two little overlapping screens */
  .logo {
    position: relative;
    width: 22px;
    height: 16px;
    flex: none;
  }
  .logo i {
    position: absolute;
    width: 14px;
    height: 10px;
    border-radius: 3px;
    border: 2px solid var(--accent);
  }
  .logo i:first-child {
    left: 0;
    top: 0;
    border-color: var(--accent-2);
  }
  .logo i:last-child {
    right: 0;
    bottom: 0;
    background: var(--bg);
    box-shadow: 0 0 6px color-mix(in srgb, var(--accent) 55%, transparent);
  }
  /* on glass the front screen needs a solid fill to cover the back one */
  :global(:root[data-style="glass"]) .logo i:last-child {
    background: var(--g-base);
  }
  h1 {
    font-size: 15px;
    font-weight: 650;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .title {
    min-width: 0;
  }
  .spacer {
    flex: 1;
    align-self: stretch;
  }
  /* the pending-update indicator: a small raised pill, the icon in the accent (amber while it waits for a session) */
  .pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex: 0 1 auto;
    height: 30px;
    padding: 0 12px 0 10px;
    border-radius: 15px;
    box-shadow: var(--raised-sm);
    font-size: 12px;
    font-weight: 600;
    color: var(--text);
    transition: box-shadow 0.15s;
  }
  .pill span {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pill :global(svg) {
    flex: none;
    color: var(--accent);
  }
  .pill.waiting :global(svg) {
    color: var(--warn);
  }
  .pill:active {
    box-shadow: var(--inset-sm);
  }
  .win {
    display: flex;
    gap: 4px;
    margin-left: 4px;
  }
  .win-btn {
    width: 30px;
    height: 30px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    color: var(--muted);
    background: transparent;
    transition:
      background-color 0.15s,
      color 0.15s;
  }
  .win-btn:hover {
    color: var(--text);
    background: color-mix(in srgb, var(--text) 8%, transparent);
  }
  .win-btn.close:hover {
    color: #fff;
    background: #e5534b;
  }
</style>
